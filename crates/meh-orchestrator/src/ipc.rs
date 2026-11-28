//! Local session discovery and newline-delimited message transport.
#[cfg(unix)]
mod unix {
    use crate::{SessionBeacon, SessionMessage};
    use std::{
        fs,
        io::{self, BufRead, BufReader, Write},
        os::unix::{
            ffi::OsStrExt,
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        path::{Path, PathBuf},
    };
    use uuid::Uuid;
    /// Uses a short, directory-relative alias when a socket path exceeds portable limits.
    fn with_socket_addr<T>(
        dir: &Path,
        file: &str,
        f: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<T> {
        let path = dir.join(file);
        if path.as_os_str().as_bytes().len() < 100 {
            return f(&path);
        }
        #[cfg(target_os = "linux")]
        {
            use std::{
                ffi::CString,
                os::fd::{AsRawFd, FromRawFd, OwnedFd},
            };
            let name = CString::new(dir.as_os_str().as_bytes()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "directory contains a NUL byte")
            })?;
            // SAFETY: name is NUL-terminated and the returned descriptor is owned below.
            let fd = unsafe {
                libc::open(
                    name.as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: open returned a valid, uniquely owned descriptor.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            f(&PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd())).join(file))
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "socket path {} exceeds the supported limit of 99 bytes",
                    path.display()
                ),
            ))
        }
    }
    pub struct SessionEndpoint {
        dir: PathBuf,
        beacon: SessionBeacon,
        listener: UnixListener,
    }
    impl SessionEndpoint {
        pub fn register(dir: impl AsRef<Path>, beacon: SessionBeacon) -> io::Result<Self> {
            let dir = dir.as_ref().to_path_buf();
            fs::create_dir_all(&dir)?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            let socket = dir.join(format!("{}.sock", beacon.session_id));
            let listener =
                with_socket_addr(&dir, &format!("{}.sock", beacon.session_id), |path| {
                    UnixListener::bind(path)
                })?;
            listener.set_nonblocking(true)?;
            let beacon_path = dir.join(format!("{}.json", beacon.session_id));
            let encoded = serde_json::to_vec(&beacon).map_err(io::Error::other)?;
            if let Err(e) = fs::write(&beacon_path, encoded) {
                let _ = fs::remove_file(socket);
                return Err(e);
            }
            Ok(Self {
                dir,
                beacon,
                listener,
            })
        }
        pub fn discover(dir: impl AsRef<Path>) -> io::Result<Vec<SessionBeacon>> {
            let mut result = Vec::new();
            let dir = dir.as_ref();
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else { continue };
                let Ok(beacon) = serde_json::from_slice::<SessionBeacon>(&bytes) else {
                    continue;
                };
                if path.file_stem().and_then(|s| s.to_str())
                    != Some(beacon.session_id.to_string().as_str())
                {
                    continue;
                }
                if process_is_gone(beacon.pid) {
                    // Only remove entries whose owning process is definitely gone. A PID
                    // reused by another process is conservatively retained.
                    let _ = fs::remove_file(&path);
                    let _ = fs::remove_file(dir.join(format!("{}.sock", beacon.session_id)));
                    continue;
                }
                result.push(beacon);
            }
            Ok(result)
        }
        pub fn send(dir: impl AsRef<Path>, message: &SessionMessage) -> io::Result<()> {
            let mut stream = with_socket_addr(
                dir.as_ref(),
                &format!("{}.sock", message.to_session),
                |path| UnixStream::connect(path),
            )?;
            serde_json::to_writer(&mut stream, message).map_err(io::Error::other)?;
            stream.write_all(b"\n")
        }
        pub fn receive(&self) -> io::Result<Option<SessionMessage>> {
            let (stream, _) = match self.listener.accept() {
                Ok(value) => value,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            };
            stream.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
            let mut line = String::new();
            BufReader::new(stream)
                .take(1_048_577)
                .read_line(&mut line)?;
            if line.len() > 1_048_576 || !line.ends_with('\n') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid message framing",
                ));
            }
            let message: SessionMessage = serde_json::from_str(&line).map_err(io::Error::other)?;
            if message.to_session != self.beacon.session_id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "wrong recipient",
                ));
            }
            Ok(Some(message))
        }
        pub fn id(&self) -> Uuid {
            self.beacon.session_id
        }
    }
    fn process_is_gone(pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return true;
        };
        if pid <= 0 {
            return true;
        }
        // Signal 0 only checks process existence; no signal is delivered.
        let status = unsafe { libc::kill(pid, 0) };
        status == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    impl Drop for SessionEndpoint {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.dir.join(format!("{}.json", self.id())));
            let _ = fs::remove_file(self.dir.join(format!("{}.sock", self.id())));
        }
    }
    use std::io::Read;
    #[cfg(test)]
    mod tests {
        use super::*;
        fn beacon() -> SessionBeacon {
            SessionBeacon {
                session_id: Uuid::new_v4(),
                pid: std::process::id(),
                cwd: PathBuf::from("."),
                active_provider: None,
                active_model: None,
                current_goal: None,
                started_at_unix: 0,
            }
        }
        #[test]
        fn accepts_messages_from_before_handoff_field() {
            let id = Uuid::new_v4();
            let value = serde_json::json!({ "from_session": id, "to_session": id, "body": "hello", "sent_at_unix": 1 });
            let message: SessionMessage = serde_json::from_value(value).unwrap();
            assert!(message.handoff.is_none());
        }
        #[test]
        fn discovery_prunes_dead_process_beacons() {
            let dir = std::env::temp_dir().join(format!("meh-stale-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let mut dead = beacon();
            dead.pid = u32::MAX;
            let path = dir.join(format!("{}.json", dead.session_id));
            fs::write(&path, serde_json::to_vec(&dead).unwrap()).unwrap();
            let socket = dir.join(format!("{}.sock", dead.session_id));
            fs::write(&socket, "stale").unwrap();
            assert!(SessionEndpoint::discover(&dir).unwrap().is_empty());
            assert!(!path.exists());
            assert!(!socket.exists());
            fs::remove_dir_all(dir).unwrap();
        }
        #[cfg(target_os = "linux")]
        #[test]
        fn long_socket_paths_exchange_and_cleanup() {
            let root = std::env::temp_dir().join(format!("meh-long-{}", Uuid::new_v4()));
            let dir = root.join("a".repeat(90)).join("b".repeat(40));
            let a = SessionEndpoint::register(&dir, beacon()).unwrap();
            let b = SessionEndpoint::register(&dir, beacon()).unwrap();
            assert!(
                dir.join(format!("{}.sock", a.id()))
                    .as_os_str()
                    .as_bytes()
                    .len()
                    > 108
            );
            assert_eq!(SessionEndpoint::discover(&dir).unwrap().len(), 2);
            for id in [a.id(), b.id()] {
                assert!(dir.join(format!("{id}.sock")).exists());
                assert!(dir.join(format!("{id}.json")).exists());
            }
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
            assert_eq!(b.receive().unwrap().unwrap().body, "hello");
            let ids = [a.id(), b.id()];
            drop(a);
            drop(b);
            for id in ids {
                assert!(!dir.join(format!("{id}.sock")).exists());
                assert!(!dir.join(format!("{id}.json")).exists());
            }
            fs::remove_dir_all(root).unwrap();
        }
        #[test]
        fn sessions_discover_and_exchange() {
            let dir = std::env::temp_dir().join(format!("meh-ipc-{}", Uuid::new_v4()));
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
            assert_eq!(b.receive().unwrap().unwrap().body, "hello");
            drop(a);
            drop(b);
            fs::remove_dir_all(dir).unwrap();
        }
    }
}
#[cfg(unix)]
pub use unix::SessionEndpoint;

#[cfg(windows)]
#[path = "ipc_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::SessionEndpoint;
