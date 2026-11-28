//! Pure snapshot types for live background work: shells (`/shells`) and subagents (`/agents`).
//!
//! The orchestrator owns the live processes/threads; the TUI and CLI only ever see these
//! cloneable, already-redacted snapshots.

use crate::TokenUsage;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Lifecycle state of a background shell command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "code")]
pub enum ShellStatus {
    /// Process alive and producing output recently.
    Running,
    /// Process alive but idle (no output for the idle threshold, or a prompt-like trailing line).
    Waiting,
    /// Process exited on its own with this exit code (`-1` when terminated by a signal).
    Exited(i32),
    /// Process was terminated through `kill`.
    Killed,
}

impl ShellStatus {
    /// `true` while the process is still alive (`Running` or `Waiting`).
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }

    /// Short human label, e.g. `Running`, `Waiting`, `Exited(0)`, `Killed`.
    pub fn label(self) -> String {
        match self {
            Self::Running => "Running".into(),
            Self::Waiting => "Waiting".into(),
            Self::Exited(code) => format!("Exited({code})"),
            Self::Killed => "Killed".into(),
        }
    }

    /// Status glyph used by `/shells` (`⏳`, `✓`, `✗`, `⊘`; `Running` callers animate a spinner).
    pub fn icon(self) -> &'static str {
        match self {
            Self::Running => "⠋",
            Self::Waiting => "⏳",
            Self::Exited(0) => "✓",
            Self::Exited(_) => "✗",
            Self::Killed => "⊘",
        }
    }
}

/// Redacted point-in-time snapshot of one background shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellTaskInfo {
    /// Stable id: `sh-1`, `sh-2`, …
    pub id: String,
    pub command: String,
    pub cwd: PathBuf,
    pub pid: Option<u32>,
    pub status: ShellStatus,
    pub started_at_unix: i64,
    pub finished_at_unix: Option<i64>,
    pub last_output_at_unix: Option<i64>,
    /// Combined stdout/stderr, secret-redacted, bounded (oldest bytes dropped first).
    pub output: String,
    /// `true` once older output has been dropped from the bounded buffer.
    #[serde(default)]
    pub output_truncated: bool,
}

/// Lifecycle state of a background subagent run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "error")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed(String),
    Cancelled,
}

impl SubagentStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed(_) => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    /// Status glyph used by `/agents` (`Running` callers animate a spinner).
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Running => "⠋",
            Self::Completed => "✓",
            Self::Failed(_) => "✗",
            Self::Cancelled => "⊘",
        }
    }
}

/// Snapshot of one subagent run tracked by the live registry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentRunInfo {
    /// Stable id: `sa-1`, `sa-2`, …
    pub id: String,
    pub role: String,
    pub provider_id: String,
    pub model_id: String,
    pub prompt: String,
    pub status: SubagentStatus,
    pub started_at_unix: i64,
    pub finished_at_unix: Option<i64>,
    pub usage: TokenUsage,
    pub estimated_cost_usd: f64,
    /// Final (or partial) output text; secret-redacted by the producer.
    pub output: String,
    pub worktree_path: Option<PathBuf>,
}

/// Seconds elapsed between `started` and `finished` (or `now` while still running).
pub fn elapsed_secs(started_at_unix: i64, finished_at_unix: Option<i64>, now_unix: i64) -> u64 {
    finished_at_unix
        .unwrap_or(now_unix)
        .saturating_sub(started_at_unix)
        .max(0) as u64
}

/// Compact duration such as `42s`, `3m05s`, `1h02m`.
pub fn format_elapsed(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_status_labels_icons_and_activity() {
        assert!(ShellStatus::Running.is_active());
        assert!(ShellStatus::Waiting.is_active());
        assert!(!ShellStatus::Exited(0).is_active());
        assert!(!ShellStatus::Killed.is_active());
        assert_eq!(ShellStatus::Exited(2).label(), "Exited(2)");
        assert_eq!(ShellStatus::Exited(0).icon(), "✓");
        assert_eq!(ShellStatus::Exited(1).icon(), "✗");
        assert_eq!(ShellStatus::Killed.icon(), "⊘");
        assert_eq!(ShellStatus::Waiting.icon(), "⏳");
    }

    #[test]
    fn subagent_status_labels() {
        assert_eq!(SubagentStatus::Failed("boom".into()).label(), "Failed");
        assert_eq!(SubagentStatus::Cancelled.icon(), "⊘");
        assert!(SubagentStatus::Running.is_active());
        assert!(!SubagentStatus::Completed.is_active());
    }

    #[test]
    fn elapsed_formatting() {
        assert_eq!(elapsed_secs(10, None, 52), 42);
        assert_eq!(elapsed_secs(10, Some(20), 99), 10);
        assert_eq!(elapsed_secs(10, None, 5), 0);
        assert_eq!(format_elapsed(42), "42s");
        assert_eq!(format_elapsed(185), "3m05s");
        assert_eq!(format_elapsed(3720), "1h02m");
    }
}
