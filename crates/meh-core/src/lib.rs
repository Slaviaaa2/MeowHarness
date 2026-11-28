//! Pure domain types and state machines for Meow Harness (`meh`).

pub mod error;
pub mod goal;
pub mod provider;
pub mod skills;
pub mod stats;
pub mod theme;
pub mod usage;

pub use error::{MehError, Result};
pub use goal::{GoalItem, GoalPhase, GoalState};
pub use provider::{
    AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus, StartupProviderState,
};
pub use skills::{InstructionDoc, SkillMetadata, SkillSource};
pub use stats::{HistorySummary, ProviderStats, SessionSummary, TokenUsage};
pub use theme::{RgbColor, ThemeConfig, ThemePalette, ThemePreset};
pub use usage::{
    QuotaWindow, QuotaWindowKind, ResetEvent, ResetEventKind, ResetTicket, UsageSnapshot,
};
