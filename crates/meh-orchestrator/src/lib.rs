//! Tool execution engine, `/goal` autonomous loop, cross-provider subagents, and cross-session IPC.

pub mod context;
pub mod goal_driver;
pub mod goal_store;
pub mod ipc;
pub mod prompt;
pub mod remote;
pub use remote::{
    build_ssh_args, check_read_only_command, execute_remote_command, remote_approval_preview,
    test_remote_connection, RemoteExecOutput, RemoteTestResult, REMOTE_OUTPUT_LIMIT,
};
pub mod secrets;
pub mod shell_manager;
pub mod subagents;
pub mod supervisor;
pub mod tool_loop;
pub mod tools;
pub mod ui_style;
pub mod web_search;

use meh_core::{GoalPhase, GoalState};
pub use meh_core::{
    PermissionDecision, PermissionMode, PermissionPolicy, ToolAccess, ToolPermissionOverride,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// Cross-provider subagent spawn specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentRequest {
    pub role: String,
    pub provider_id: String,
    pub model_id: Option<String>,
    pub prompt: String,
    pub isolated_worktree: bool,
}

/// Presence beacon written to `~/.meh/sessions/<session-id>.json` for `/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBeacon {
    pub session_id: Uuid,
    pub pid: u32,
    pub cwd: PathBuf,
    pub active_provider: Option<String>,
    pub active_model: Option<String>,
    pub current_goal: Option<String>,
    pub started_at_unix: i64,
}

/// Structured context handed from one session to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPacket {
    pub summary: String,
    pub files: Vec<PathBuf>,
}

/// Inter-session message sent over `~/.meh/sessions/<session-id>.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMessage {
    pub from_session: Uuid,
    pub to_session: Uuid,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffPacket>,
    pub sent_at_unix: i64,
}

/// Coordinates `/goal` transitions including rate-limit pause & auto-resume.
pub struct GoalCoordinator;

impl GoalCoordinator {
    pub fn pause_for_rate_limit(goal: &mut GoalState, now_unix: i64) {
        goal.phase = GoalPhase::RateLimitPaused;
        goal.updated_at_unix = now_unix;
    }

    pub fn resume_after_reset(goal: &mut GoalState, provider_id: Option<String>, now_unix: i64) {
        if let Some(pid) = provider_id {
            goal.active_provider_id = Some(pid);
        }
        goal.phase = GoalPhase::Executing;
        goal.updated_at_unix = now_unix;
    }
}

impl GoalCoordinator {
    /// Start a planned goal after its checklist has been defined.
    pub fn start(
        goal: &mut GoalState,
        provider_id: String,
        now_unix: i64,
    ) -> Result<(), &'static str> {
        if goal.phase != GoalPhase::Planning {
            return Err("goal is not planning");
        }
        goal.active_provider_id = Some(provider_id);
        goal.phase = GoalPhase::Executing;
        goal.updated_at_unix = now_unix;
        Ok(())
    }
    /// Switch to a ready fallback or pause until capacity returns.
    pub fn on_rate_limit(
        goal: &mut GoalState,
        fallback: Option<String>,
        now_unix: i64,
    ) -> Result<(), &'static str> {
        if goal.phase != GoalPhase::Executing {
            return Err("goal is not executing");
        }
        match fallback {
            Some(id) => {
                goal.active_provider_id = Some(id);
                goal.updated_at_unix = now_unix;
            }
            None => Self::pause_for_rate_limit(goal, now_unix),
        }
        Ok(())
    }
    pub fn on_recovery(goal: &mut GoalState, provider_id: String, now_unix: i64) -> bool {
        if goal.phase != GoalPhase::RateLimitPaused {
            return false;
        }
        Self::resume_after_reset(goal, Some(provider_id), now_unix);
        true
    }
    pub fn begin_verification(goal: &mut GoalState, now_unix: i64) -> Result<(), &'static str> {
        if goal.phase != GoalPhase::Executing || goal.items.iter().any(|item| !item.done) {
            return Err("goal has unfinished items or is not executing");
        }
        goal.phase = GoalPhase::Verifying;
        goal.updated_at_unix = now_unix;
        Ok(())
    }
    /// Select a ready fallback in caller-provided priority order, or pause.
    pub fn failover(
        goal: &mut GoalState,
        candidates: &[(String, meh_core::ProviderStatus)],
        enabled: bool,
        now_unix: i64,
    ) -> Result<(), &'static str> {
        let fallback = if enabled {
            candidates
                .iter()
                .find(|(id, status)| {
                    status.is_ready() && goal.active_provider_id.as_ref() != Some(id)
                })
                .map(|(id, _)| id.clone())
        } else {
            None
        };
        Self::on_rate_limit(goal, fallback, now_unix)
    }
    /// Execute the configured verification command through the permission gate.
    pub fn verify(
        goal: &mut GoalState,
        tools: &tools::ToolEngine,
        approved: bool,
        now_unix: i64,
    ) -> std::io::Result<std::process::Output> {
        if goal.phase != GoalPhase::Verifying {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "goal is not verifying",
            ));
        }
        let command = goal.verification_cmd.as_deref().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "verification command is required",
            )
        })?;
        let output = tools.shell(command, approved)?;
        Self::verification_finished(goal, output.status.success(), now_unix)
            .map_err(std::io::Error::other)?;
        Ok(output)
    }
    pub fn verification_finished(
        goal: &mut GoalState,
        success: bool,
        now_unix: i64,
    ) -> Result<(), &'static str> {
        if goal.phase != GoalPhase::Verifying {
            return Err("goal is not verifying");
        }
        goal.phase = if success {
            GoalPhase::Completed
        } else {
            GoalPhase::Failed
        };
        goal.updated_at_unix = now_unix;
        Ok(())
    }
}

#[cfg(test)]
mod goal_tests {
    use super::*;
    #[test]
    fn pause_recover_and_verify_goal() {
        let mut goal = GoalState::new("test", 0);
        GoalCoordinator::start(&mut goal, "first".into(), 1).unwrap();
        GoalCoordinator::failover(
            &mut goal,
            &[
                ("first".into(), meh_core::ProviderStatus::Ready),
                ("second".into(), meh_core::ProviderStatus::Ready),
            ],
            true,
            2,
        )
        .unwrap();
        assert_eq!(goal.active_provider_id.as_deref(), Some("second"));
        GoalCoordinator::on_rate_limit(&mut goal, None, 2).unwrap();
        assert_eq!(goal.phase, GoalPhase::RateLimitPaused);
        assert!(GoalCoordinator::on_recovery(&mut goal, "second".into(), 3));
        assert_eq!(goal.active_provider_id.as_deref(), Some("second"));
        GoalCoordinator::begin_verification(&mut goal, 4).unwrap();
        GoalCoordinator::verification_finished(&mut goal, true, 5).unwrap();
        assert_eq!(goal.phase, GoalPhase::Completed);
    }
}
