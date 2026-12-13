//! Pure domain types and state machines for Meow Harness (`meh`).

pub mod connect;
pub mod effort;
pub mod error;
pub mod goal;
pub mod model_catalog;
pub mod permissions;
pub mod provider;
pub mod secrets;
pub mod skills;
pub mod stats;
pub mod tasks;
pub mod theme;
pub mod usage;

pub use connect::{
    mcp_connector, parse_remote_target, validate_remote_host, validate_remote_host_config,
    validate_remote_id, validate_remote_user, App, AppLink, McpConnectorCatalogEntry,
    McpConnectorTransport, RemoteAccessMode, RemoteHostConfig, RemoteValidationError,
    MCP_CONNECTOR_CATALOG, WORKSPACE_ROOT_PLACEHOLDER,
};
pub use effort::{CliToolMode, ReasoningEffort};
pub use error::{MehError, Result};
pub use goal::{GoalItem, GoalPhase, GoalState};
pub use model_catalog::{
    default_models_for_kind, enrich_model_info, estimate_cost_usd, format_context_window,
    format_model_ref, format_usd_rate, is_plan_covered_kind, lookup_model, model_info,
    ModelPricing, ModelRef,
};
pub use permissions::{
    ManagedToolSpec, PermissionDecision, PermissionMode, PermissionPolicy, ToolAccess,
    ToolPermissionOverride, MANAGED_TOOLS,
};
pub use provider::{
    AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus, StartupProviderState,
};
pub use secrets::{
    normalize_secret_name, secret_env_var, secret_store_key, validate_secret_name, SecretDelivery,
    SecretMetadata, SecretScope, SECRET_INDEX_KEY,
};
pub use skills::{InstructionDoc, SkillMetadata, SkillSource};
pub use stats::{HistorySummary, ProviderStats, SessionSummary, TokenUsage};
pub use tasks::{
    elapsed_secs, format_elapsed, ShellStatus, ShellTaskInfo, SubagentRunInfo, SubagentStatus,
};
pub use theme::{
    parse_hex_rgb, BorderStyle, HeaderStyle, RgbColor, SpinnerStyle, ThemeAppearance, ThemeConfig,
    ThemePalette, ThemePreset, UiDensity,
};
pub use usage::{
    QuotaWindow, QuotaWindowKind, ResetEvent, ResetEventKind, ResetTicket, UsageSnapshot,
};
