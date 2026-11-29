//! SSH argument construction for remote execution.
use meh_core::RemoteHostConfig;
use std::{io, path::PathBuf};

/// Quote a string as a single POSIX shell word.
pub fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Construct hardened SSH arguments. The command is passed as one remote shell argument.
pub fn build_ssh_args(remote: &RemoteHostConfig, command: &str) -> io::Result<Vec<String>> {
    remote
        .validate()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    if command.trim().is_empty() || command.contains('\0') || command.len() > 16 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid remote command",
        ));
    }
    let mut args = Vec::new();
    for option in [
        "BatchMode=yes".to_string(),
        format!("ConnectTimeout={}", remote.connect_timeout_secs),
        "ServerAliveInterval=15".to_string(),
        "ServerAliveCountMax=2".to_string(),
        format!(
            "StrictHostKeyChecking={}",
            if remote.strict_host_key_checking {
                "yes"
            } else {
                "accept-new"
            }
        ),
        "PasswordAuthentication=no".to_string(),
        "KbdInteractiveAuthentication=no".to_string(),
        "ForwardAgent=no".to_string(),
        "ClearAllForwardings=yes".to_string(),
        "PermitLocalCommand=no".to_string(),
    ] {
        args.extend(["-o".into(), option]);
    }
    args.extend(["-T".into(), "-p".into(), remote.port.to_string()]);
    if let Some(identity) = &remote.identity_file {
        let path = if let Ok(rest) = identity.strip_prefix("~") {
            PathBuf::from(
                std::env::var_os("HOME")
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?,
            )
            .join(rest)
        } else {
            identity.clone()
        };
        let metadata = std::fs::metadata(&path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "identity file is not a regular file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "identity file permissions too open (chmod 600 {})",
                        path.display()
                    ),
                ));
            }
        }
        let path = path.into_os_string().into_string().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "identity path is not UTF-8")
        })?;
        args.extend(["-o".into(), "IdentitiesOnly=yes".into(), "-i".into(), path]);
    }
    args.extend([
        "--".into(),
        remote.destination(),
        match &remote.working_dir {
            Some(dir) => format!("cd {} && {}", shell_single_quote(dir), command),
            None => command.to_string(),
        },
    ]);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ssh_args_and_quoting() {
        let mut r = RemoteHostConfig::new("test", "user", "example.com");
        r.strict_host_key_checking = false;
        r.working_dir = Some("/it's here".into());
        let args = build_ssh_args(&r, "pwd").unwrap();
        assert!(args.contains(&"BatchMode=yes".into()));
        assert!(args.contains(&"StrictHostKeyChecking=accept-new".into()));
        assert_eq!(
            &args[args.len() - 3..],
            &["--", "user@example.com", "cd '/it'\\''s here' && pwd"]
        );
        r.host = "-oProxyCommand=x".into();
        assert!(build_ssh_args(&r, "pwd").is_err());
    }

    #[test]
    fn ssh_args_security_invariants() {
        for strict in [true, false] {
            let mut r = RemoteHostConfig::new("prod", "deploy", "example.com");
            r.strict_host_key_checking = strict;
            r.port = 2222;
            let args = build_ssh_args(&r, "uptime").unwrap();
            let joined = args.join(" ");
            assert!(joined.contains("-o BatchMode=yes"), "{joined}");
            assert!(joined.contains("-o ConnectTimeout=10"), "{joined}");
            assert!(joined.contains("-o ServerAliveInterval=15"), "{joined}");
            assert!(joined.contains("-o ServerAliveCountMax=2"), "{joined}");
            assert!(joined.contains("-o PasswordAuthentication=no"), "{joined}");
            assert!(joined.contains("-o PermitLocalCommand=no"), "{joined}");
            assert!(joined.contains("-p 2222"), "{joined}");
            assert!(!joined.contains("StrictHostKeyChecking=no"), "{joined}");
            assert!(!joined.contains("/dev/null"), "{joined}");
            let expected = if strict {
                "StrictHostKeyChecking=yes"
            } else {
                "StrictHostKeyChecking=accept-new"
            };
            assert!(args.iter().any(|a| a == expected), "{joined}");
            let sep = args.iter().position(|a| a == "--").unwrap();
            assert_eq!(args[sep + 1], "deploy@example.com");
            assert_eq!(args[sep + 2], "uptime");
            assert_eq!(args.len(), sep + 3, "command is the single final argument");
            assert!(args[..sep].iter().all(|a| !a.contains("example.com")));
        }
    }

    #[test]
    fn ssh_args_reject_injection_and_bad_commands() {
        let base = RemoteHostConfig::new("prod", "deploy", "example.com");
        let mut r = base.clone();
        r.user = "-oProxyCommand=sh".into();
        assert!(build_ssh_args(&r, "ls").is_err());
        let mut r = base.clone();
        r.port = 0;
        assert!(build_ssh_args(&r, "ls").is_err());
        let mut r = base.clone();
        r.identity_file = Some(PathBuf::from("-oProxyCommand=sh"));
        assert!(build_ssh_args(&r, "ls").is_err());
        assert!(build_ssh_args(&base, "").is_err());
        assert!(build_ssh_args(&base, "ls\0rm").is_err());
        assert!(build_ssh_args(&base, &"a".repeat(16 * 1024 + 1)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn identity_file_must_exist_and_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("id_ed25519");
        std::fs::write(&key, "not a real key").unwrap();
        let mut r = RemoteHostConfig::new("prod", "deploy", "example.com");
        r.identity_file = Some(key.clone());
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = build_ssh_args(&r, "ls").unwrap_err();
        assert!(err.to_string().contains("chmod 600"), "{err}");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let args = build_ssh_args(&r, "ls").unwrap();
        let i = args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(args[i + 1], key.to_string_lossy());
        assert!(args.contains(&"IdentitiesOnly=yes".to_string()));
        r.identity_file = Some(dir.path().join("missing"));
        assert!(build_ssh_args(&r, "ls").is_err());
        r.identity_file = Some(dir.path().to_path_buf());
        assert!(build_ssh_args(&r, "ls").is_err());
    }

    #[test]
    fn approval_preview_shows_target_mode_and_sanitized_command() {
        let mut r = RemoteHostConfig::new("prod", "deploy", "example.com");
        r.access_mode = meh_core::RemoteAccessMode::ReadOnly;
        assert_eq!(
            remote_approval_preview(&r, "ls\n-la"),
            "[REMOTE deploy@example.com:22 (ReadOnly)] $ ls?-la"
        );
    }
}

/// Maximum combined captured output from a remote command.
pub const REMOTE_OUTPUT_LIMIT: usize = 64 * 1024;

/// Conservatively accept only simple inspection commands without shell expansion.
pub fn check_read_only_command(command: &str) -> Result<(), String> {
    if command
        .chars()
        .any(|c| c.is_control() || "<>&;`$\\\"'(){}*?[]~".contains(c))
    {
        return Err(
            "shell operators, quoting, and expansion are not allowed in read-only mode".into(),
        );
    }
    for segment in command.split('|') {
        let words: Vec<&str> = segment.split_whitespace().collect();
        let Some(&program) = words.first() else {
            return Err("empty pipeline segment".into());
        };
        // Path-qualified names can point to an arbitrary executable.
        if program.contains('/') {
            return Err("path-qualified commands are not allowed".into());
        }
        let allowed = match program {
            "ls" => &["-l", "-a", "-la", "-al", "-h"][..],
            "cat" => &["-n", "-b"][..],
            "df" => &["-h", "-i"][..],
            "uptime" => &[][..],
            "ps" => &["aux", "-ef"][..],
            "grep" => &["-i", "-n", "-v", "-E", "-F"][..],
            "journalctl" => &["-n", "--no-pager"][..],
            "git" if matches!(words.get(1), Some(&("status" | "log"))) => {
                &["--oneline", "--short", "--porcelain", "-5"][..]
            }
            _ => {
                return Err(format!(
                    "command '{program}' is not permitted in read-only mode"
                ))
            }
        };
        for word in words.iter().skip(1) {
            if word.starts_with('-') && !allowed.contains(word) {
                return Err(format!(
                    "option '{word}' is not permitted in read-only mode"
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RemoteTestResult {
    pub ok: bool,
    pub elapsed_ms: u64,
    pub message: String,
    pub hint: Option<String>,
}
#[derive(Debug, Clone)]
pub struct RemoteExecOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
    pub elapsed_ms: u64,
}

pub fn remote_approval_preview(remote: &RemoteHostConfig, command: &str) -> String {
    let command: String = command
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    format!(
        "[REMOTE {} ({})] $ {}",
        remote.display_target(),
        remote.access_mode.label(),
        command
    )
}

pub fn execute_remote_command(
    remote: &RemoteHostConfig,
    command: &str,
    secrets: &crate::secrets::SecretVault,
    timeout_secs: u64,
) -> io::Result<RemoteExecOutput> {
    execute_with_program(
        std::ffi::OsStr::new("ssh"),
        remote,
        command,
        secrets,
        timeout_secs,
    )
}

fn execute_with_program(
    program: &std::ffi::OsStr,
    remote: &RemoteHostConfig,
    command: &str,
    secrets: &crate::secrets::SecretVault,
    timeout_secs: u64,
) -> io::Result<RemoteExecOutput> {
    use std::{
        io::Read,
        process::{Command, Stdio},
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    if !remote.enabled {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("remote '{}' is disabled", remote.id),
        ));
    }
    if remote.access_mode == meh_core::RemoteAccessMode::ReadOnly {
        check_read_only_command(command)
            .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, e))?;
    }
    let args = build_ssh_args(remote, command)?;
    let start = Instant::now();
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let shared = Arc::new(Mutex::new((Vec::<u8>::new(), Vec::<u8>::new(), false)));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let readers: Vec<_> = [
        Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
        Box::new(child.stderr.take().unwrap()),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, mut pipe)| {
        let shared = Arc::clone(&shared);
        let done = done_tx.clone();
        std::thread::spawn(move || {
            // Signal completion even if the reader panics or errors out.
            struct Done(std::sync::mpsc::Sender<()>);
            impl Drop for Done {
                fn drop(&mut self) {
                    let _ = self.0.send(());
                }
            }
            let _done = Done(done);
            let mut buf = [0; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut data = shared.lock().unwrap_or_else(|e| e.into_inner());
                let remaining = REMOTE_OUTPUT_LIMIT.saturating_sub(data.0.len() + data.1.len());
                let take = n.min(remaining);
                if index == 0 {
                    data.0.extend_from_slice(&buf[..take]);
                } else {
                    data.1.extend_from_slice(&buf[..take]);
                }
                if take < n {
                    data.2 = true;
                }
            }
        })
    })
    .collect();
    let timeout = Duration::from_secs(if timeout_secs == 0 {
        60
    } else {
        timeout_secs.clamp(1, 600)
    });
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status, false);
        }
        if start.elapsed() >= timeout {
            child.kill()?;
            break (child.wait()?, true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(done_tx);
    // A descendant (e.g. an ssh ControlMaster from the user's config) can keep the pipes open
    // after `ssh` exits, so never block forever on the readers: give them a bounded grace period.
    let grace = if timed_out {
        Duration::from_millis(200)
    } else {
        Duration::from_secs(2)
    };
    let deadline = Instant::now() + grace;
    let mut finished = 0;
    while finished < readers.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || done_rx.recv_timeout(left).is_err() {
            break;
        }
        finished += 1;
    }
    drop(readers);
    let data = shared.lock().unwrap_or_else(|e| e.into_inner());
    Ok(RemoteExecOutput {
        exit_code: status.code(),
        stdout: secrets.redact_output(&String::from_utf8_lossy(&data.0)),
        stderr: secrets.redact_output(&String::from_utf8_lossy(&data.1)),
        timed_out,
        truncated: data.2,
        elapsed_ms: start.elapsed().as_millis().min(u64::MAX as u128) as u64,
    })
}

pub fn test_remote_connection(remote: &RemoteHostConfig) -> RemoteTestResult {
    let start = std::time::Instant::now();
    if !remote.enabled {
        return RemoteTestResult {
            ok: false,
            elapsed_ms: 0,
            message: "remote is disabled".into(),
            hint: None,
        };
    }
    let mut test = remote.clone();
    test.access_mode = meh_core::RemoteAccessMode::Allow;
    let result = execute_remote_command(
        &test,
        "echo meh-remote-ok",
        &crate::secrets::SecretVault::default(),
        60,
    );
    let elapsed_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
    match result {
        Ok(output) => {
            let ok = output.exit_code == Some(0)
                && output.stdout.contains("meh-remote-ok")
                && !output.timed_out;
            let lower = output.stderr.to_lowercase();
            let hint = if lower.contains("host key")
                || lower.contains("remote host identification has changed")
            {
                Some("verify the host fingerprint out-of-band, then add it with `ssh-keyscan -p <port> <host> >> ~/.ssh/known_hosts` or connect once interactively with `ssh -p <port> <user>@<host>`")
            } else if lower.contains("permission denied") {
                Some("check the SSH key and ssh-agent; BatchMode does not prompt for passwords")
            } else if [
                "timed out",
                "could not resolve hostname",
                "connection refused",
                "no route to host",
            ]
            .iter()
            .any(|s| lower.contains(s))
            {
                Some("check hostname, network connectivity, port and firewall")
            } else {
                None
            };
            let tail: String = output
                .stderr
                .chars()
                .rev()
                .take(400)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            RemoteTestResult {
                ok,
                elapsed_ms,
                message: if ok {
                    "connection succeeded".into()
                } else {
                    format!("connection failed: {tail}")
                },
                hint: hint.map(str::to_owned),
            }
        }
        Err(e) => RemoteTestResult {
            ok: false,
            elapsed_ms,
            hint: (e.kind() == io::ErrorKind::NotFound)
                .then(|| "install OpenSSH client (ssh) and ensure it is on PATH".into()),
            message: e.to_string(),
        },
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    #[test]
    fn read_only_commands() {
        for cmd in [
            "ls -la /var/log",
            "cat /etc/os-release",
            "df -h",
            "uptime",
            "git status",
            "git log --oneline -5",
            "journalctl -n 50 --no-pager",
            "ps aux | grep nginx",
        ] {
            assert!(check_read_only_command(cmd).is_ok(), "{cmd}");
        }
        for cmd in [
            "rm -rf /",
            "/bin/rm x",
            "sudo ls",
            "echo hi > f",
            "ls; rm x",
            "ls && rm x",
            "cat $(whoami)",
            "cat `id`",
            "sed -i s/a/b/ f",
            "git push",
            "git reset --hard",
            "git checkout .",
            "find . -delete",
            "find . -exec rm {} ;",
            "tee f",
            "ls | xargs rm",
            "env rm x",
            "curl -o f http://x",
            "systemctl restart nginx",
            "apt install x",
            "kill 1",
            "dd if=/dev/zero of=/dev/sda",
            "bash -c 'rm x'",
        ] {
            assert!(check_read_only_command(cmd).is_err(), "{cmd}");
        }
    }
}

#[cfg(all(test, unix))]
mod execution_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    fn script(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        (dir, path)
    }
    #[test]
    fn execution_cap_timeout_and_disabled() {
        let mut remote = RemoteHostConfig::new("test", "user", "example.com");
        let vault = crate::secrets::SecretVault::default();
        let (_dir, path) = script("yes x | head -c 100000");
        let result = execute_with_program(path.as_os_str(), &remote, "pwd", &vault, 5).unwrap();
        assert!(result.truncated);
        assert_eq!(
            result.stdout.len() + result.stderr.len(),
            REMOTE_OUTPUT_LIMIT
        );
        let (_dir, path) = script("exec sleep 30");
        let start = std::time::Instant::now();
        assert!(
            execute_with_program(path.as_os_str(), &remote, "pwd", &vault, 1)
                .unwrap()
                .timed_out
        );
        assert!(start.elapsed().as_secs() < 5);
        remote.enabled = false;
        assert_eq!(
            execute_with_program(path.as_os_str(), &remote, "pwd", &vault, 1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        remote.enabled = true;
        let (_dir, path) = script(r#"printf 'args:%s\n' "$@"; echo token=hunter2-secret >&2"#);
        let mut vault = crate::secrets::SecretVault::default();
        vault
            .store(
                "api_token",
                "hunter2-secret",
                meh_core::SecretScope::Session,
                meh_core::SecretDelivery::Env,
                "test",
            )
            .unwrap();
        let out = execute_with_program(path.as_os_str(), &remote, "uptime", &vault, 5).unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout.contains("args:BatchMode=yes"), "{}", out.stdout);
        assert!(out
            .stdout
            .contains("args:--\nargs:user@example.com\nargs:uptime"));
        assert!(!out.stderr.contains("hunter2-secret"), "{}", out.stderr);
        assert!(out.stderr.contains("[REDACTED]"), "{}", out.stderr);
        // A background descendant holding the pipes open must not hang the call.
        let (_dir, path) = script("(sleep 30) & echo started");
        let start = std::time::Instant::now();
        let out = execute_with_program(path.as_os_str(), &remote, "uptime", &vault, 20).unwrap();
        assert!(!out.timed_out);
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
        remote.access_mode = meh_core::RemoteAccessMode::ReadOnly;
        assert_eq!(
            execute_with_program(path.as_os_str(), &remote, "rm -rf /", &vault, 1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
