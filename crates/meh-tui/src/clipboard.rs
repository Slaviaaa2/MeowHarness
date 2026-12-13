//! Clipboard helpers for TUI responses.
use std::{
    io::{self, Write},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardBackend {
    WlCopy,
    Xclip,
    Xsel,
    Pbcopy,
    Osc52Only,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOutcome {
    pub native_tool: Option<&'static str>,
    pub osc52: bool,
    pub bytes: usize,
    pub lines: usize,
    pub error: Option<String>,
}
impl CopyOutcome {
    pub fn summary(&self) -> String {
        let size = if self.bytes >= 1_048_576 {
            format!("{:.1} MB", self.bytes as f64 / 1_048_576.)
        } else if self.bytes >= 1024 {
            format!("{:.1} KB", self.bytes as f64 / 1024.)
        } else {
            format!("{} B", self.bytes)
        };
        let mut via = Vec::new();
        if let Some(t) = self.native_tool {
            via.push(t)
        }
        if self.osc52 {
            via.push("OSC 52")
        }
        format!(
            "Copied {} lines ({size}) to clipboard{}",
            self.lines,
            if via.is_empty() {
                String::new()
            } else {
                format!(" via {}", via.join(" + "))
            }
        )
    }
}
fn base64(input: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in input.chunks(3) {
        let n = ((c[0] as u32) << 16)
            | (((*c.get(1).unwrap_or(&0)) as u32) << 8)
            | (*c.get(2).unwrap_or(&0) as u32);
        o.push(T[((n >> 18) & 63) as usize] as char);
        o.push(T[((n >> 12) & 63) as usize] as char);
        o.push(if c.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        o.push(if c.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    o
}
pub fn osc52_sequence(text: &str) -> String {
    osc52_with_tmux(text, std::env::var_os("TMUX").is_some())
}
fn osc52_with_tmux(text: &str, tmux: bool) -> String {
    let seq = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    if tmux {
        format!("\x1bPtmux;{}\x1b\\", seq.replace('\x1b', "\x1b\x1b"))
    } else {
        seq
    }
}
pub fn detect_backends<F: Fn(&str) -> bool>(exists: F) -> Vec<ClipboardBackend> {
    let mut v = Vec::new();
    if cfg!(target_os = "macos") {
        if exists("pbcopy") {
            v.push(ClipboardBackend::Pbcopy)
        }
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        if exists("wl-copy") {
            v.push(ClipboardBackend::WlCopy)
        }
    } else if std::env::var_os("DISPLAY").is_some() {
        if exists("xclip") {
            v.push(ClipboardBackend::Xclip)
        }
        if exists("xsel") {
            v.push(ClipboardBackend::Xsel)
        }
    }
    if v.is_empty() {
        v.push(ClipboardBackend::Osc52Only)
    }
    v
}
pub fn copy_to_clipboard(text: &str) -> CopyOutcome {
    let seq = osc52_sequence(text);
    let osc52 = io::stdout()
        .write_all(seq.as_bytes())
        .and_then(|_| io::stdout().flush())
        .is_ok();
    let tools = detect_backends(command_on_path);
    let mut native = None;
    let mut error = None;
    if let Some(b) = tools
        .first()
        .filter(|b| !matches!(b, ClipboardBackend::Osc52Only))
    {
        let (name, args) = match b {
            ClipboardBackend::WlCopy => ("wl-copy", vec![]),
            ClipboardBackend::Xclip => ("xclip", vec!["-selection", "clipboard"]),
            ClipboardBackend::Xsel => ("xsel", vec!["--clipboard", "--input"]),
            ClipboardBackend::Pbcopy => ("pbcopy", vec![]),
            _ => unreachable!(),
        };
        match Command::new(name)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                use std::thread;
                let mut stdin = child.stdin.take();
                let data = text.as_bytes().to_vec();
                let writer = thread::spawn(move || {
                    if let Some(mut s) = stdin.take() {
                        s.write_all(&data).ok();
                    }
                });
                let start = std::time::Instant::now();
                loop {
                    if let Ok(Some(status)) = child.try_wait() {
                        let _ = writer.join();
                        if status.success() {
                            native = Some(name)
                        } else {
                            error = Some(format!("{name} exited unsuccessfully"))
                        }
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(2) {
                        let _ = child.kill();
                        let _ = writer.join();
                        error = Some(format!("{name} timed out"));
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
            Err(e) => error = Some(e.to_string()),
        }
    }
    CopyOutcome {
        native_tool: native,
        osc52,
        bytes: text.len(),
        lines: text.lines().count(),
        error,
    }
}
/// Whether an executable named `name` exists on `PATH` (no process spawn).
fn command_on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(name);
            candidate.is_file() && is_executable(&candidate)
        })
    })
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &std::path::Path) -> bool {
    true
}

/// Body of the last fenced (```` ``` ```` or `~~~`) code block, without the fences.
/// An unclosed final fence runs to the end of the text.
pub fn last_fenced_code_block(markdown: &str) -> Option<String> {
    // (fence char, fence length, body start offset)
    let mut active: Option<(u8, usize, usize)> = None;
    let mut last = None;
    let mut offset = 0;
    for line in markdown.split_inclusive('\n') {
        let bytes = line.trim_start().as_bytes();
        if let Some(&first) = bytes.first().filter(|b| matches!(b, b'`' | b'~')) {
            let n = bytes.iter().take_while(|&&b| b == first).count();
            if n >= 3 {
                match active {
                    Some((open, open_len, start)) => {
                        let rest = std::str::from_utf8(&bytes[n..]).unwrap_or("x");
                        if open == first && n >= open_len && rest.trim().is_empty() {
                            last = Some(
                                markdown[start..offset]
                                    .trim_end_matches('\n')
                                    .trim_end_matches('\r')
                                    .to_string(),
                            );
                            active = None;
                        }
                    }
                    None => active = Some((first, n, offset + line.len())),
                }
            }
        }
        offset += line.len();
    }
    if let Some((_, _, start)) = active {
        last = Some(markdown[start..].to_string());
    }
    last
}
/// One clipboard reader to try: program, arguments and extra environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardReader {
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub env: Vec<(&'static str, String)>,
}

/// Session facts that decide which clipboard readers can work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipboardEnv {
    pub wayland_display: Option<String>,
    pub x_display: Option<String>,
    pub ssh: bool,
}

impl ClipboardEnv {
    /// Read the environment. Outside SSH, a missing `WAYLAND_DISPLAY` / `DISPLAY` (stripped by
    /// tmux, IDE terminals or service managers) is recovered from the sockets of the desktop
    /// session; over SSH that desktop is the remote one, so nothing is guessed.
    pub fn detect() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let ssh = var("SSH_CONNECTION").is_some() || var("SSH_TTY").is_some();
        let mut env = Self {
            wayland_display: var("WAYLAND_DISPLAY"),
            x_display: var("DISPLAY"),
            ssh,
        };
        if !ssh {
            if env.wayland_display.is_none() {
                env.wayland_display = var("XDG_RUNTIME_DIR").and_then(|dir| {
                    first_socket(std::path::Path::new(&dir), "wayland-", |rest| {
                        rest.chars().all(|c| c.is_ascii_digit())
                    })
                });
            }
            if env.x_display.is_none() {
                env.x_display = first_socket(std::path::Path::new("/tmp/.X11-unix"), "X", |rest| {
                    rest.chars().all(|c| c.is_ascii_digit())
                })
                .map(|name| format!(":{}", &name[1..]));
            }
        }
        env
    }
}

/// Lowest-sorted entry of `dir` named `<prefix><rest>` with `valid(rest)`.
fn first_socket(
    dir: &std::path::Path,
    prefix: &str,
    valid: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| {
            n.strip_prefix(prefix)
                .is_some_and(|rest| !rest.is_empty() && valid(rest))
        })
        .collect();
    names.sort();
    names.into_iter().next()
}

/// Readers to try in order on Linux/BSD, given the session and which programs exist.
pub fn unix_clipboard_readers(
    env: &ClipboardEnv,
    exists: impl Fn(&str) -> bool,
) -> Vec<ClipboardReader> {
    let mut readers = Vec::new();
    if let Some(display) = &env.wayland_display {
        if exists("wl-paste") {
            readers.push(ClipboardReader {
                program: "wl-paste",
                args: &["--no-newline", "--type", "text"],
                env: vec![("WAYLAND_DISPLAY", display.clone())],
            });
        }
    }
    if let Some(display) = &env.x_display {
        let env = vec![("DISPLAY", display.clone())];
        if exists("xclip") {
            readers.push(ClipboardReader {
                program: "xclip",
                args: &["-selection", "clipboard", "-o"],
                env: env.clone(),
            });
        }
        if exists("xsel") {
            readers.push(ClipboardReader {
                program: "xsel",
                args: &["--clipboard", "--output"],
                env,
            });
        }
    }
    readers
}

const TERMINAL_PASTE_HINT: &str =
    "Paste with your terminal instead (Ctrl+Shift+V, Shift+Insert or right-click → Paste).";

/// Read the system clipboard as text for Ctrl+V, for terminals that send the chord instead
/// of pasting (GNOME Terminal / Cinnamon, Konsole, kitty, …). The built-in X11 / Wayland /
/// macOS / Windows client is tried first, then `wl-paste`, `xclip`, `xsel`, `pbpaste` or
/// PowerShell; the error says why none worked.
pub fn read_clipboard() -> Result<String, String> {
    let mut errors = Vec::new();
    match read_native() {
        Ok(text) if !text.is_empty() => return Ok(text),
        Ok(_) => errors.push("clipboard has no text".to_string()),
        Err(error) => errors.push(error),
    }
    let env = ClipboardEnv::detect();
    let readers = if cfg!(target_os = "macos") {
        vec![ClipboardReader {
            program: "pbpaste",
            args: &[],
            env: vec![],
        }]
    } else if cfg!(windows) {
        vec![ClipboardReader {
            program: "powershell",
            args: &["-NoProfile", "-Command", "Get-Clipboard -Raw"],
            env: vec![],
        }]
    } else {
        unix_clipboard_readers(&env, command_on_path)
    };
    for reader in &readers {
        match run_reader(reader) {
            Ok(text) if !text.is_empty() => return Ok(text),
            Ok(_) => errors.push(format!("{}: clipboard has no text", reader.program)),
            Err(error) => errors.push(error),
        }
    }
    let unix = !cfg!(target_os = "macos") && !cfg!(windows);
    Err(
        if unix && env.ssh && env.wayland_display.is_none() && env.x_display.is_none() {
            format!("Ctrl+V cannot reach your local clipboard over SSH. {TERMINAL_PASTE_HINT}")
        } else {
            errors.dedup();
            format!("{}. {TERMINAL_PASTE_HINT}", errors.join("; "))
        },
    )
}

/// Built-in clipboard client (X11 / Wayland data-control / macOS / Windows), bounded so a
/// stuck selection owner cannot freeze the UI.
fn read_native() -> Result<String, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let text = arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.get_text())
            .map_err(|e| e.to_string());
        let _ = tx.send(text);
    });
    rx.recv_timeout(Duration::from_secs(3))
        .unwrap_or_else(|_| Err("clipboard request timed out".to_string()))
}

fn run_reader(reader: &ClipboardReader) -> Result<String, String> {
    let name = reader.program;
    let mut child = Command::new(name)
        .args(reader.args)
        .envs(reader.env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        io::Read::read_to_end(&mut stdout, &mut buf).map(|_| buf)
    });
    let err = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = io::Read::read_to_string(&mut stderr, &mut buf);
        buf
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() > Duration::from_secs(3) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name} timed out"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("{name}: {e}")),
        }
    };
    let bytes = out
        .join()
        .map_err(|_| format!("{name} reader panicked"))?
        .map_err(|e| format!("{name}: {e}"))?;
    let stderr = err.join().unwrap_or_default();
    if !status.success() {
        let detail = stderr.lines().next().unwrap_or("").trim();
        return Err(if detail.is_empty() {
            format!("{name} failed ({status})")
        } else {
            format!("{name}: {detail}")
        });
    }
    String::from_utf8(bytes).map_err(|_| format!("{name}: clipboard does not contain text"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn b64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy")
    }
    #[test]
    fn framing() {
        assert_eq!(osc52_with_tmux("x", false), "\x1b]52;c;eA==\x07");
        assert!(osc52_with_tmux("x", true).starts_with("\x1bPtmux;"));
    }
    #[test]
    fn fences() {
        assert_eq!(
            last_fenced_code_block("```rs\na\n```\n~~~\nb\n~~~"),
            Some("b".into())
        );
        assert_eq!(last_fenced_code_block("```x\nabc"), Some("abc".into()));
        assert_eq!(last_fenced_code_block("none"), None);
        assert_eq!(
            last_fenced_code_block("````md\n```inner\nx\n```\n````\ntail"),
            Some("```inner\nx\n```".into())
        );
    }
    #[test]
    fn summary() {
        let o = CopyOutcome {
            native_tool: Some("wl-copy"),
            osc52: true,
            bytes: 1200,
            lines: 42,
            error: None,
        };
        assert_eq!(
            o.summary(),
            "Copied 42 lines (1.2 KB) to clipboard via wl-copy + OSC 52"
        );
    }

    #[test]
    fn readers_follow_the_session_and_installed_tools() {
        let all = |_: &str| true;
        let wayland = ClipboardEnv {
            wayland_display: Some("wayland-1".into()),
            x_display: Some(":0".into()),
            ssh: false,
        };
        let names: Vec<_> = unix_clipboard_readers(&wayland, all)
            .iter()
            .map(|r| r.program)
            .collect();
        assert_eq!(names, ["wl-paste", "xclip", "xsel"]);
        let wl = &unix_clipboard_readers(&wayland, all)[0];
        assert_eq!(wl.env, [("WAYLAND_DISPLAY", "wayland-1".to_string())]);
        // XWayland fallback when only xclip exists.
        let only_xclip = unix_clipboard_readers(&wayland, |n| n == "xclip");
        assert_eq!(only_xclip[0].env, [("DISPLAY", ":0".to_string())]);
        // Plain SSH has no display, so nothing is tried.
        let ssh = ClipboardEnv {
            ssh: true,
            ..ClipboardEnv::default()
        };
        assert!(unix_clipboard_readers(&ssh, all).is_empty());
    }

    #[test]
    fn first_socket_picks_matching_lowest_entry() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["wayland-1", "wayland-1.lock", "wayland-0", "other"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let digits = |rest: &str| rest.chars().all(|c| c.is_ascii_digit());
        assert_eq!(
            first_socket(dir.path(), "wayland-", digits).as_deref(),
            Some("wayland-0")
        );
        assert_eq!(first_socket(dir.path(), "X", digits), None);
    }
}
