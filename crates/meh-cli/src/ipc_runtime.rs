//! Session presence and messaging for the interactive client.
#[cfg(any(unix, windows))]
mod implementation {
    use meh_config::AppConfig;
    use meh_orchestrator::{ipc::SessionEndpoint, HandoffPacket, SessionBeacon, SessionMessage};
    use meh_tui::{dashboard::SessionInfo, TuiEvent};
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
        process::Command,
        sync::mpsc::{self, Sender},
        thread::{self, JoinHandle},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    use uuid::Uuid;

    fn now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    }
    fn directory() -> PathBuf {
        meh_config::global_meh_dir().join("sessions")
    }
    fn repo_identity(cwd: &Path) -> Option<PathBuf> {
        let output = Command::new("git")
            .args(["rev-parse", "--git-common-dir"])
            .current_dir(cwd)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let value = String::from_utf8(output.stdout).ok()?;
        let path = PathBuf::from(value.trim_end_matches(['\r', '\n']));
        (if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        })
        .canonicalize()
        .ok()
    }
    fn same_repo(a: &Path, b: &Path) -> bool {
        let a = a.canonicalize().ok();
        let b = b.canonicalize().ok();
        match (a, b) {
            (Some(a), Some(b)) if a == b => true,
            (Some(a), Some(b)) => match (repo_identity(&a), repo_identity(&b)) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            },
            _ => false,
        }
    }
    pub struct Sessions {
        dir: PathBuf,
        id: Uuid,
        cwd: PathBuf,
        stop: Sender<()>,
        thread: Option<JoinHandle<()>>,
    }
    impl Sessions {
        pub fn start(config: &AppConfig, tx: Sender<TuiEvent>, id: Uuid) -> std::io::Result<Self> {
            Self::start_in_with_id(directory(), config, tx, id)
        }
        #[cfg(test)]
        fn start_in(
            dir: PathBuf,
            config: &AppConfig,
            tx: Sender<TuiEvent>,
        ) -> std::io::Result<Self> {
            Self::start_in_with_id(dir, config, tx, Uuid::new_v4())
        }
        fn start_in_with_id(
            dir: PathBuf,
            config: &AppConfig,
            tx: Sender<TuiEvent>,
            id: Uuid,
        ) -> std::io::Result<Self> {
            let cwd = std::env::current_dir()?.canonicalize()?;
            let provider = config.general.default_provider.clone();
            let model = provider
                .as_ref()
                .and_then(|id| config.providers.iter().find(|p| &p.id == id))
                .and_then(|p| p.default_model.clone());
            let beacon = SessionBeacon {
                session_id: id,
                pid: std::process::id(),
                cwd: cwd.clone(),
                active_provider: provider,
                active_model: model,
                current_goal: None,
                started_at_unix: now(),
            };
            let id = beacon.session_id;
            let endpoint = SessionEndpoint::register(&dir, beacon)?;
            let (stop, receive_stop) = mpsc::channel();
            let discovery_dir = dir.clone();
            let discovery_cwd = cwd.clone();
            let thread = thread::spawn(move || {
                let mut next_scan = std::time::Instant::now();
                let mut warned = HashSet::new();
                loop {
                    if std::time::Instant::now() >= next_scan {
                        if let Ok(beacons) = SessionEndpoint::discover(&discovery_dir) {
                            for other in beacons {
                                if other.session_id != id
                                    && !warned.contains(&other.session_id)
                                    && same_repo(&discovery_cwd, &other.cwd)
                                {
                                    warned.insert(other.session_id);
                                    let _ = tx.send(TuiEvent::Entry(meh_tui::TimelineEntry::System(format!("Session {} is using the same repository; concurrent edits may conflict.", other.session_id))));
                                }
                            }
                        }
                        next_scan = std::time::Instant::now() + Duration::from_secs(5);
                    }
                    match endpoint.receive() {
                        Ok(Some(message)) => {
                            let event = match message.handoff {
                                Some(handoff) => TuiEvent::SessionHandoff {
                                    from: message.from_session.to_string(),
                                    summary: handoff.summary,
                                    files: handoff.files,
                                },
                                None => TuiEvent::SessionMessage {
                                    from: message.from_session.to_string(),
                                    body: message.body,
                                },
                            };
                            if tx.send(event).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            if tx
                                .send(TuiEvent::Entry(meh_tui::TimelineEntry::System(format!(
                                    "Session message error: {error}"
                                ))))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    match receive_stop.recv_timeout(Duration::from_millis(100)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            });
            Ok(Self {
                dir,
                id,
                cwd,
                stop,
                thread: Some(thread),
            })
        }
        pub fn discover(&self) -> std::io::Result<Vec<SessionInfo>> {
            let mut result = SessionEndpoint::discover(&self.dir)?
                .into_iter()
                .map(|beacon| {
                    let same_project = same_repo(&self.cwd, &beacon.cwd);
                    SessionInfo {
                        id: beacon.session_id.to_string(),
                        cwd: beacon.cwd.display().to_string(),
                        provider: beacon.active_provider,
                        model: beacon.active_model,
                        same_project,
                        is_current: beacon.session_id == self.id,
                    }
                })
                .collect::<Vec<_>>();
            result.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(result)
        }
        pub fn send(&self, id: &str, body: String) -> std::io::Result<()> {
            let target = Uuid::parse_str(id)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
            SessionEndpoint::send(
                &self.dir,
                &SessionMessage {
                    from_session: self.id,
                    to_session: target,
                    body,
                    handoff: None,
                    sent_at_unix: now(),
                },
            )
        }
    }
    impl Drop for Sessions {
        fn drop(&mut self) {
            let _ = self.stop.send(());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
    pub fn show_sessions() -> anyhow::Result<()> {
        let dir = directory();
        if !dir.exists() {
            println!("No active sessions.");
            return Ok(());
        }
        let sessions = SessionEndpoint::discover(&dir)?;
        if sessions.is_empty() {
            println!("No active sessions.");
        }
        for session in sessions {
            println!(
                "{}  pid={}  {}  {} / {}",
                session.session_id,
                session.pid,
                session.cwd.display(),
                session.active_provider.as_deref().unwrap_or("-"),
                session.active_model.as_deref().unwrap_or("-")
            );
        }
        Ok(())
    }
    pub fn send_message(id: &str, text: String) -> anyhow::Result<()> {
        let to_session = Uuid::parse_str(id)?;
        SessionEndpoint::send(
            directory(),
            &SessionMessage {
                from_session: Uuid::new_v4(),
                to_session,
                body: text,
                handoff: None,
                sent_at_unix: now(),
            },
        )?;
        Ok(())
    }
    pub fn send_handoff(id: &str, summary: String, files: Vec<PathBuf>) -> anyhow::Result<()> {
        let to_session = Uuid::parse_str(id)?;
        SessionEndpoint::send(
            directory(),
            &SessionMessage {
                from_session: Uuid::new_v4(),
                to_session,
                body: String::new(),
                handoff: Some(HandoffPacket { summary, files }),
                sent_at_unix: now(),
            },
        )?;
        Ok(())
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn common_git_repository_includes_linked_worktrees() {
            let root = std::env::temp_dir().join(format!("meh-repo-{}", Uuid::new_v4()));
            let other = root.with_extension("worktree");
            std::fs::create_dir_all(&root).unwrap();
            let git = |args: &[&str]| {
                let result = Command::new("git")
                    .args(args)
                    .current_dir(&root)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
            };
            git(&["init", "-q"]);
            git(&["config", "user.name", "Test"]);
            git(&["config", "user.email", "test@example.invalid"]);
            std::fs::write(root.join("file"), "test").unwrap();
            git(&["add", "file"]);
            git(&["commit", "-qm", "initial"]);
            git(&[
                "worktree",
                "add",
                "--detach",
                other.to_str().unwrap(),
                "HEAD",
            ]);
            assert!(same_repo(&root, &other));
            assert!(!same_repo(&root, std::env::temp_dir().as_path()));
            std::fs::remove_dir_all(other).unwrap();
            std::fs::remove_dir_all(root).unwrap();
        }
        #[test]
        fn sessions_exchange_messages_and_cleanup() {
            let dir = std::env::temp_dir().join(format!("meh-cli-ipc-{}", Uuid::new_v4()));
            let (tx, _rx) = mpsc::channel();
            let (peer_tx, peer_rx) = mpsc::channel();
            let a = Sessions::start_in(dir.clone(), &AppConfig::default(), tx).unwrap();
            let b = Sessions::start_in(dir.clone(), &AppConfig::default(), peer_tx).unwrap();
            assert_eq!(a.discover().unwrap().len(), 2);
            a.send(&b.id.to_string(), "hello".into()).unwrap();
            SessionEndpoint::send(
                &dir,
                &SessionMessage {
                    from_session: a.id,
                    to_session: b.id,
                    body: String::new(),
                    handoff: Some(HandoffPacket {
                        summary: "next step".into(),
                        files: vec!["src/lib.rs".into()],
                    }),
                    sent_at_unix: now(),
                },
            )
            .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut message_seen = false;
            let mut handoff_seen = false;
            let mut warning_seen = false;
            while !(message_seen && handoff_seen && warning_seen) {
                let event = peer_rx
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .unwrap();
                match event {
                    TuiEvent::SessionMessage { body, .. } => message_seen = body == "hello",
                    TuiEvent::SessionHandoff { summary, files, .. } => {
                        handoff_seen =
                            summary == "next step" && files == vec![PathBuf::from("src/lib.rs")]
                    }
                    TuiEvent::Entry(meh_tui::TimelineEntry::System(text)) => {
                        warning_seen |= text.contains("concurrent edits may conflict")
                    }
                    _ => {}
                }
            }
            drop(a);
            drop(b);
            assert!(SessionEndpoint::discover(&dir).unwrap().is_empty());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
#[cfg(any(unix, windows))]
pub use implementation::*;
#[cfg(not(any(unix, windows)))]
mod unsupported {
    use meh_config::AppConfig;
    use meh_tui::{dashboard::SessionInfo, TuiEvent};
    use std::sync::mpsc::Sender;
    pub struct Sessions;
    impl Sessions {
        pub fn start(_: &AppConfig, _: Sender<TuiEvent>, _: uuid::Uuid) -> std::io::Result<Self> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "session IPC is unsupported on this platform",
            ))
        }
        pub fn discover(&self) -> std::io::Result<Vec<SessionInfo>> {
            unreachable!()
        }
        pub fn send(&self, _: &str, _: String) -> std::io::Result<()> {
            unreachable!()
        }
    }
    pub fn show_sessions() -> anyhow::Result<()> {
        anyhow::bail!("session IPC is unsupported on this platform")
    }
    pub fn send_handoff(_: &str, _: String, _: Vec<std::path::PathBuf>) -> anyhow::Result<()> {
        anyhow::bail!("session IPC is unsupported on this platform")
    }
    pub fn send_message(_: &str, _: String) -> anyhow::Result<()> {
        anyhow::bail!("session IPC is unsupported on this platform")
    }
}
#[cfg(not(any(unix, windows)))]
pub use unsupported::*;
