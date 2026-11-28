use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Lifecycle phase of an autonomous `/goal` run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalPhase {
    Planning,
    Executing,
    Verifying,
    RateLimitPaused,
    Completed,
    Failed,
}

/// Single step in a `/goal` checklist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalItem {
    pub title: String,
    pub done: bool,
}

/// Persistent autonomous `/goal` state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalState {
    pub id: Uuid,
    pub objective: String,
    pub phase: GoalPhase,
    pub items: Vec<GoalItem>,
    pub verification_cmd: Option<String>,
    pub active_provider_id: Option<String>,
    pub updated_at_unix: i64,
}

impl GoalState {
    pub fn new(objective: impl Into<String>, updated_at_unix: i64) -> Self {
        Self {
            id: Uuid::new_v4(),
            objective: objective.into(),
            phase: GoalPhase::Planning,
            items: Vec::new(),
            verification_cmd: None,
            active_provider_id: None,
            updated_at_unix,
        }
    }
}
