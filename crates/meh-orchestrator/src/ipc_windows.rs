//! Windows session transport. Pipe access is restricted to the creating owner.
use crate::{SessionBeacon, SessionMessage};
use interprocess::{
    local_socket::{
        prelude::*, GenericNamespaced, Listener, ListenerNonblockingMode, ListenerOptions, Stream,
    },
    os::windows::{local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor},
};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;
use widestring::U16CString;
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE},
    System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
};

const MAX_MESSAGE: usize = 1_048_576;
struct Pending {
    stream: Stream,
    data: Vec<u8>,
    started: Instant,
}
pub struct SessionEndpoint {
    dir: PathBuf,
    beacon: SessionBeacon,
    listener: Listener,
    pending: Mutex<Option<Pending>>,
}
fn pipe_name(id: Uuid) -> String {
    format!("meh-session-{id}")
}
impl SessionEndpoint {
    pub fn register(dir: impl AsRef<Path>, beacon: SessionBeacon) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        // Owner Rights provides access only to the account owning the pipe. The
        // interprocess listener also rejects remote clients by default.
        let sddl = U16CString::from_str("D:P(A;;GA;;;OW)").map_err(io::Error::other)?;
        let descriptor = SecurityDescriptor::deserialize(&sddl)?;
        let name = pipe_name(beacon.session_id);
        let listener = ListenerOptions::new()
            .name(name.to_ns_name::<GenericNamespaced>()?)
            .security_descriptor(descriptor)
            .nonblocking(ListenerNonblockingMode::Both)
            .create_sync()?;
        let path = dir.join(format!("{}.json", beacon.session_id));
        let data = serde_json::to_vec(&beacon).map_err(io::Error::other)?;
        fs::write(&path, data)?;
        Ok(Self {
            dir,
            beacon,
            listener,
            pending: Mutex::new(None),
        })
    }
    pub fn discover(dir: impl AsRef<Path>) -> io::Result<Vec<SessionBeacon>> {
        let mut result = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(data) = fs::read(&path) else { continue };
            let Ok(beacon) = serde_json::from_slice::<SessionBeacon>(&data) else {
                continue;
            };
            if path.file_stem().and_then(|s| s.to_str())
                != Some(beacon.session_id.to_string().as_str())
            {
                continue;
            }
            if process_is_gone(beacon.pid) {
                let _ = fs::remove_file(path);
            } else {
                result.push(beacon);
            }
        }
        Ok(result)
    }
    pub fn send(_dir: impl AsRef<Path>, message: &SessionMessage) -> io::Result<()> {
        let name = pipe_name(message.to_session);
        let mut stream = Stream::connect(name.to_ns_name::<GenericNamespaced>()?)?;
        let data = serde_json::to_vec(message).map_err(io::Error::other)?;
        if data.len() > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message too large",
            ));
        }
        stream.write_all(&data)?;
        stream.write_all(b"\n")
    }
    pub fn receive(&self) -> io::Result<Option<SessionMessage>> {
        let mut slot = self
            .pending
            .lock()
            .map_err(|_| io::Error::other("session listener unavailable"))?;
        if slot.is_none() {
            match self.listener.accept() {
                Ok(stream) => {
                    *slot = Some(Pending {
                        stream,
                        data: Vec::new(),
                        started: Instant::now(),
                    })
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            }
        }
        let pending = slot.as_mut().expect("pending connection inserted above");
        if pending.started.elapsed() > Duration::from_secs(1) {
            *slot = None;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "session message timed out",
            ));
        }
        let mut buffer = [0u8; 4096];
        loop {
            match pending.stream.read(&mut buffer) {
                // A nonblocking pipe can report zero bytes while the client is
                // still connected. The bounded deadline also handles disconnects.
                Ok(0) => return Ok(None),
                Ok(n) => {
                    pending.data.extend_from_slice(&buffer[..n]);
                    if pending.data.len() > MAX_MESSAGE + 1 {
                        *slot = None;
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "session message too large",
                        ));
                    }
                    if pending.data.contains(&b'\n') {
                        if pending.data.last() != Some(&b'\n')
                            || pending.data.iter().filter(|&&b| b == b'\n').count() != 1
                        {
                            *slot = None;
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "invalid session framing",
                            ));
                        }
                        let message: io::Result<SessionMessage> =
                            serde_json::from_slice(&pending.data).map_err(io::Error::other);
                        *slot = None;
                        let message = message?;
                        if message.to_session != self.beacon.session_id {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "wrong recipient",
                            ));
                        }
                        return Ok(Some(message));
                    }
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(232) =>
                {
                    return Ok(None)
                }
                Err(e) => {
                    *slot = None;
                    return Err(e);
                }
            }
        }
    }
    pub fn id(&self) -> Uuid {
        self.beacon.session_id
    }
}
fn process_is_gone(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    // Opening is read-only. Access denied and other ambiguous errors are retained.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
    }
    let mut code = 0;
    let success = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe {
        CloseHandle(handle);
    }
    success != 0 && code != STILL_ACTIVE as u32
}
impl Drop for SessionEndpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join(format!("{}.json", self.id())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn beacon() -> SessionBeacon {
        SessionBeacon {
            session_id: Uuid::new_v4(),
            pid: std::process::id(),
            cwd: std::env::current_dir().unwrap(),
            active_provider: None,
            active_model: None,
            current_goal: None,
            started_at_unix: 0,
        }
    }
    #[test]
    fn sessions_discover_exchange_and_cleanup() {
        let dir = std::env::temp_dir().join(format!("meh-ipc-win-{}", Uuid::new_v4()));
        let a = SessionEndpoint::register(&dir, beacon()).unwrap();
        let b = SessionEndpoint::register(&dir, beacon()).unwrap();
        assert_eq!(SessionEndpoint::discover(&dir).unwrap().len(), 2);
        SessionEndpoint::send(
            &dir,
            &SessionMessage {
                from_session: a.id(),
                to_session: b.id(),
                body: "hello".into(),
                handoff: None,
                sent_at_unix: 0,
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(message) = b.receive().unwrap() {
                assert_eq!(message.body, "hello");
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        drop(a);
        drop(b);
        assert!(SessionEndpoint::discover(&dir).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
