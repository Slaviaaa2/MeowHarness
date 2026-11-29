//! Cached local time zone offset for usage displays.
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

fn parse_offset(s: &str) -> Option<i32> {
    let s = s.trim().as_bytes();
    if s.len() != 5 || !s[1..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let sign = match s[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours = i32::from(s[1] - b'0') * 10 + i32::from(s[2] - b'0');
    let mins = i32::from(s[3] - b'0') * 10 + i32::from(s[4] - b'0');
    if hours > 23 || mins > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + mins * 60))
}

/// Get the cached local offset in seconds, falling back to UTC.
pub fn local_utc_offset_secs() -> i32 {
    static OFFSET: OnceLock<i32> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        if let Ok(offset) = time::UtcOffset::current_local_offset() {
            return offset.whole_seconds();
        }
        let Ok(mut child) = Command::new("date")
            .arg("+%z")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return 0;
        };
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    return child
                        .wait_with_output()
                        .ok()
                        .and_then(|o| String::from_utf8(o.stdout).ok())
                        .and_then(|s| parse_offset(&s))
                        .unwrap_or(0)
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return 0;
                }
            }
        }
    })
}
/// Prime the local offset cache early in startup.
pub fn init_local_offset() {
    let _ = local_utc_offset_secs();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+0900"), Some(32400));
        assert_eq!(parse_offset("-0530"), Some(-19800));
        assert_eq!(parse_offset("+0960"), None);
    }
}
