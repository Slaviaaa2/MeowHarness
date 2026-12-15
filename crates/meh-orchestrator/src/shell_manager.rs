//! Background shell process registry.
use crate::secrets::{SecretVault, ShellSecretEnv};
use meh_core::{ShellStatus, ShellTaskInfo};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 64 * 1024;
/// After the process exits, its output readers get this long to reach end-of-file before
/// the task is reported as exited anyway (a detached grandchild may keep a pipe open).
const DRAIN_GRACE: Duration = Duration::from_secs(1);
struct Task {
    info: ShellTaskInfo,
    child: Child,
    last: Instant,
    _env: Option<ShellSecretEnv>,
    /// Output readers (stdout, stderr) that have not reached end-of-file.
    open_readers: u8,
    /// Exit code and when the exit was first seen.
    exit: Option<(i32, Instant)>,
}
impl Task {
    /// The exit code once the process has exited and its output has been read (or the
    /// readers had [`DRAIN_GRACE`] to finish).
    fn finished(&mut self) -> Option<i32> {
        if self.exit.is_none() {
            if let Ok(Some(exit)) = self.child.try_wait() {
                self.exit = Some((exit.code().unwrap_or(-1), Instant::now()));
            }
        }
        match self.exit {
            Some((code, seen)) if self.open_readers == 0 || seen.elapsed() >= DRAIN_GRACE => {
                Some(code)
            }
            _ => None,
        }
    }
}
struct State {
    next: u64,
    version: u64,
    tasks: BTreeMap<u64, Task>,
}
pub struct ShellManager {
    state: Arc<Mutex<State>>,
    idle: Duration,
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn key(id: &str) -> Option<u64> {
    id.strip_prefix("sh-")?.parse().ok()
}
impl Default for ShellManager {
    fn default() -> Self {
        Self::new()
    }
}
impl ShellManager {
    pub fn new() -> Self {
        Self::with_idle_threshold(3)
    }
    pub fn with_idle_threshold(idle_secs: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                next: 1,
                version: 0,
                tasks: BTreeMap::new(),
            })),
            idle: Duration::from_secs(idle_secs),
        }
    }
    fn refresh(&self, s: &mut State) {
        let mut changes = 0;
        for task in s.tasks.values_mut() {
            if !task.info.status.is_active() {
                continue;
            }
            let status = match task.finished() {
                // Reported once all output has been read, so the output is complete.
                Some(code) => {
                    task.info.finished_at_unix = Some(now());
                    task._env = None;
                    ShellStatus::Exited(code)
                }
                None if task.exit.is_some() => ShellStatus::Running,
                _ if task.last.elapsed() >= self.idle
                    || (!task.info.output.is_empty()
                        && !task.info.output.ends_with('\n')
                        && task.last.elapsed() >= Duration::from_millis(500)) =>
                {
                    ShellStatus::Waiting
                }
                _ => ShellStatus::Running,
            };
            if task.info.status != status {
                task.info.status = status;
                changes += 1;
            }
        }
        s.version += changes;
    }
    pub fn spawn(
        &self,
        command: &str,
        cwd: &Path,
        secrets: &SecretVault,
    ) -> meh_core::Result<ShellTaskInfo> {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.arg("-c").arg(command);
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(command);
            c
        };
        let env = secrets.prepare_shell_env()?;
        env.apply(&mut cmd);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setpgid is async-signal-safe and uses only the child PID.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setpgid(0, 0) == 0 {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error())
                    }
                });
            }
        }
        let mut child = cmd
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let mut s = self.state.lock().unwrap();
        let n = s.next;
        s.next += 1;
        let info = ShellTaskInfo {
            id: format!("sh-{n}"),
            command: secrets.redact_output(command),
            cwd: cwd.to_path_buf(),
            pid: Some(child.id()),
            status: ShellStatus::Running,
            started_at_unix: now(),
            finished_at_unix: None,
            last_output_at_unix: None,
            output: String::new(),
            output_truncated: false,
        };
        s.tasks.insert(
            n,
            Task {
                info: info.clone(),
                child,
                last: Instant::now(),
                _env: Some(env),
                open_readers: 2,
                exit: None,
            },
        );
        s.version += 1;
        drop(s);
        for mut reader in [Box::new(stdout) as Box<dyn Read + Send>, Box::new(stderr)] {
            let state = self.state.clone();
            let redactor = secrets.redactor();
            std::thread::spawn(move || {
                let mut pending = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let count = reader.read(&mut buf).unwrap_or(0);
                    pending.extend_from_slice(&buf[..count]);
                    // Retain a suffix long enough to prevent secrets split across reads leaking.
                    let keep = redactor.max_secret_len().saturating_sub(1);
                    let safe = if count == 0 {
                        pending.len()
                    } else {
                        pending.len().saturating_sub(keep)
                    };
                    // Redact the entire pending buffer before taking a safe prefix; delay partial matches.
                    if safe > 0 || count == 0 {
                        let text = String::from_utf8_lossy(&pending).into_owned();
                        // Only publish valid UTF-8; retain incomplete code points for the next read.
                        let valid = std::str::from_utf8(&pending)
                            .map(|_| pending.len())
                            .unwrap_or_else(|e| e.valid_up_to());
                        let boundary = if count == 0 {
                            pending.len()
                        } else {
                            redactor.safe_prefix(&text, safe.min(valid))
                        };
                        let piece = redactor.redact(&String::from_utf8_lossy(&pending[..boundary]));
                        pending.drain(..boundary);
                        if !piece.is_empty() {
                            let mut s = state.lock().unwrap();
                            if let Some(t) = s.tasks.get_mut(&n) {
                                t.info.output.push_str(&piece);
                                if t.info.output.len() > LIMIT {
                                    let mut cut = t.info.output.len() - LIMIT;
                                    while !t.info.output.is_char_boundary(cut) {
                                        cut += 1;
                                    }
                                    t.info.output.drain(..cut);
                                    t.info.output_truncated = true;
                                }
                                t.last = Instant::now();
                                t.info.last_output_at_unix = Some(now());
                                s.version += 1;
                            }
                        }
                    }
                    if count == 0 {
                        if let Some(t) = state.lock().unwrap().tasks.get_mut(&n) {
                            t.open_readers = t.open_readers.saturating_sub(1);
                        }
                        break;
                    }
                }
            });
        }
        let state = Arc::downgrade(&self.state);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(100));
            let Some(state) = state.upgrade() else { break };
            let mut s = state.lock().unwrap();
            let Some(task) = s.tasks.get_mut(&n) else {
                break;
            };
            if !task.info.status.is_active() {
                break;
            }
            if let Some(code) = task.finished() {
                task.info.status = ShellStatus::Exited(code);
                task.info.finished_at_unix = Some(now());
                task._env = None;
                s.version += 1;
                break;
            }
        });
        Ok(info)
    }
    pub fn list(&self) -> Vec<ShellTaskInfo> {
        let mut s = self.state.lock().unwrap();
        self.refresh(&mut s);
        s.tasks.values().rev().map(|t| t.info.clone()).collect()
    }
    pub fn get(&self, id: &str) -> Option<ShellTaskInfo> {
        self.list().into_iter().find(|t| t.id == id)
    }
    pub fn version(&self) -> u64 {
        let mut s = self.state.lock().unwrap();
        self.refresh(&mut s);
        s.version
    }
    pub fn has_active(&self) -> bool {
        self.list().iter().any(|t| t.status.is_active())
    }
    pub fn send_input(&self, id: &str, input: &str) -> Result<ShellTaskInfo, String> {
        let mut s = self.state.lock().unwrap();
        self.refresh(&mut s);
        let t = s
            .tasks
            .get_mut(&key(id).ok_or("unknown shell")?)
            .ok_or("unknown shell")?;
        if !t.info.status.is_active() {
            return Err("shell is not running".into());
        }
        let stdin = t.child.stdin.as_mut().ok_or("stdin closed")?;
        stdin
            .write_all(input.as_bytes())
            .and_then(|_| {
                if input.ends_with('\n') {
                    Ok(())
                } else {
                    stdin.write_all(b"\n")
                }
            })
            .and_then(|_| stdin.flush())
            .map_err(|e| e.to_string())?;
        t.last = Instant::now();
        t.info.status = ShellStatus::Running;
        let info = t.info.clone();
        s.version += 1;
        Ok(info)
    }
    pub fn kill(&self, id: &str) -> Result<ShellTaskInfo, String> {
        let mut s = self.state.lock().unwrap();
        self.refresh(&mut s);
        let t = s
            .tasks
            .get_mut(&key(id).ok_or("unknown shell")?)
            .ok_or("unknown shell")?;
        if !t.info.status.is_active() {
            return Err("shell is not running".into());
        }
        t.child.stdin.take();
        #[cfg(unix)]
        if let Some(pid) = t.info.pid {
            // Kill descendants in the shell's process group before reaping the shell.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        t.child.kill().map_err(|e| e.to_string())?;
        let _ = t.child.wait();
        t.info.status = ShellStatus::Killed;
        t.info.finished_at_unix = Some(now());
        t._env = None;
        let info = t.info.clone();
        s.version += 1;
        Ok(info)
    }
    pub fn remove_finished(&self, id: &str) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        self.refresh(&mut s);
        let n = key(id).ok_or("unknown shell")?;
        if s.tasks
            .get(&n)
            .ok_or("unknown shell")?
            .info
            .status
            .is_active()
        {
            return Err("shell is running".into());
        }
        s.tasks.remove(&n);
        s.version += 1;
        Ok(())
    }
    pub fn kill_all(&self) {
        for t in self.list() {
            if t.status.is_active() {
                let _ = self.kill(&t.id);
            }
        }
    }
}
impl Drop for ShellManager {
    fn drop(&mut self) {
        self.kill_all();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    fn wait_for(
        m: &ShellManager,
        id: &str,
        predicate: impl Fn(&ShellTaskInfo) -> bool,
    ) -> ShellTaskInfo {
        for _ in 0..200 {
            let t = m.get(id).unwrap();
            if predicate(&t) {
                return t;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("shell did not reach expected state: {:?}", m.get(id));
    }
    #[test]
    fn interactive_and_remove() {
        let m = ShellManager::with_idle_threshold(0);
        let t = m
            .spawn(
                "read line; echo got:$line",
                Path::new("."),
                &SecretVault::default(),
            )
            .unwrap();
        wait_for(&m, &t.id, |t| t.status == ShellStatus::Waiting);
        assert!(m.remove_finished(&t.id).is_err());
        m.send_input(&t.id, "hello").unwrap();
        wait_for(&m, &t.id, |t| {
            t.status == ShellStatus::Exited(0) && t.output.contains("got:hello")
        });
        m.remove_finished(&t.id).unwrap();
    }
    #[test]
    fn kill_and_truncate() {
        let m = ShellManager::new();
        let t = m
            .spawn("sleep 30", Path::new("."), &SecretVault::default())
            .unwrap();
        assert_eq!(m.kill(&t.id).unwrap().status, ShellStatus::Killed);
        let t = m
            .spawn(
                "yes x | head -c 70000",
                Path::new("."),
                &SecretVault::default(),
            )
            .unwrap();
        let t = wait_for(&m, &t.id, |t| t.output_truncated && !t.status.is_active());
        assert!(t.output.len() <= LIMIT);
    }

    #[test]
    fn secrets_are_injected_and_redacted_from_background_shell_output() {
        use meh_core::{SecretDelivery, SecretScope};
        let mut vault = SecretVault::default();
        vault
            .store(
                "api_tok",
                "super-secret-env-val",
                SecretScope::Session,
                SecretDelivery::Env,
                "test env",
            )
            .unwrap();
        vault
            .store(
                "sudo_pw",
                "super-secret-file-val",
                SecretScope::Session,
                SecretDelivery::File,
                "test file",
            )
            .unwrap();
        let m = ShellManager::new();
        let t = m
            .spawn(
                "echo env=$MEH_SECRET_API_TOK; echo file=$(cat \"$MEH_SECRET_FILE_SUDO_PW\")",
                Path::new("."),
                &vault,
            )
            .unwrap();
        let done = wait_for(&m, &t.id, |t| matches!(t.status, ShellStatus::Exited(0)));
        assert!(done.output.contains("env=[REDACTED]"), "{}", done.output);
        assert!(done.output.contains("file=[REDACTED]"), "{}", done.output);
        assert!(!done.output.contains("super-secret-env-val"));
        assert!(!done.output.contains("super-secret-file-val"));
    }
}
