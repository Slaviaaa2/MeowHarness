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
/// Read the system clipboard as text with the platform's native tool
/// (`wl-paste`, `xclip`, `xsel`, `pbpaste`, PowerShell). Used for Ctrl+V in terminals
/// that deliver the chord as a key instead of a bracketed paste.
pub fn read_clipboard() -> Result<String, String> {
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbpaste", &[])]
    } else if cfg!(windows) {
        &[(
            "powershell",
            &["-NoProfile", "-Command", "Get-Clipboard -Raw"],
        )]
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        &[
            ("wl-paste", &["--no-newline"]),
            ("xclip", &["-selection", "clipboard", "-o"]),
        ]
    } else {
        &[
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
        ]
    };
    let Some((name, args)) = candidates
        .iter()
        .find(|(name, _)| cfg!(windows) || command_on_path(name))
    else {
        return Err("No clipboard tool found (install wl-clipboard or xclip), or paste with your terminal's paste shortcut.".into());
    };
    let mut child = Command::new(name)
        .args(*args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        io::Read::read_to_end(&mut stdout, &mut buf).map(|_| buf)
    });
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = reader
                    .join()
                    .map_err(|_| format!("{name} reader panicked"))?
                    .map_err(|e| format!("{name}: {e}"))?;
                if !status.success() {
                    return Err(format!(
                        "{name} could not read the clipboard (is it empty?)"
                    ));
                }
                return String::from_utf8(bytes)
                    .map_err(|_| "Clipboard does not contain text.".to_string());
            }
            Ok(None) if start.elapsed() > Duration::from_secs(2) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{name} timed out"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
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
}
