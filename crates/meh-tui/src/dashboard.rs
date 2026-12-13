//! View state and requests for interactive modals (`/providers`, `/model`, `/permissions`,
//! `/usage`, `/history`, `/sessions`, `/login`, `/help`).
use crate::{commands, ActiveModal, AppState};
use crate::{ConnectMcpTarget, ConnectScope};
use crossterm::event::KeyCode;
use meh_config::AppConfig;
use meh_core::{
    default_models_for_kind, enrich_model_info, format_model_ref, model_info, validate_secret_name,
    HistorySummary, ModelInfo, PermissionMode, PermissionPolicy, ProviderConfig, ProviderKind,
    ProviderStatus, ResetEvent, ResetEventKind, SecretDelivery, SecretMetadata, SecretScope,
    StartupProviderState, UsageSnapshot, MANAGED_TOOLS,
};
use meh_core::{RemoteAccessMode, RemoteHostConfig};
use std::collections::{HashMap, VecDeque};
use zeroize::Zeroize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectSection {
    All,
    Mcp,
    Apps,
    Agents,
    Remotes,
}

#[derive(Clone, PartialEq, Eq, Default)]
pub struct LoginSubmission {
    pub template: usize,
    pub id: String,
    pub endpoint: String,
    pub model: String,
    pub secret: String,
}
impl std::fmt::Debug for LoginSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginSubmission")
            .field("template", &self.template)
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("secret", &"[redacted]")
            .finish()
    }
}
impl Drop for LoginSubmission {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// Masked secret submission from the `/secrets` modal. Value is zeroized on drop and redacted in Debug.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SecretSubmission {
    pub name: String,
    pub value: String,
    pub scope: SecretScope,
    pub delivery: SecretDelivery,
    pub prompt: String,
}
impl std::fmt::Debug for SecretSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretSubmission")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .field("scope", &self.scope)
            .field("delivery", &self.delivery)
            .field("prompt", &self.prompt)
            .finish()
    }
}
impl Drop for SecretSubmission {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashboardAction {
    RefreshConnect,
    ConnectAddMcpPreset {
        preset_id: String,
        scope: ConnectScope,
        install: bool,
        url: Option<String>,
    },
    ConnectAddMcpCustom {
        name: String,
        scope: ConnectScope,
        target: ConnectMcpTarget,
    },
    ConnectRemoveMcp {
        name: String,
        scope: ConnectScope,
    },
    ConnectReconnectMcp,
    /// Run an ACP `initialize` handshake against `meh --acp`.
    TestAcpBridge,
    /// Write (or remove) the Meow Harness entry in another app's settings.
    ConnectSetupApp {
        app: meh_core::App,
        remove: bool,
    },
    ConnectAddAcpAgent {
        id: String,
        command: String,
        args: Vec<String>,
    },
    ConnectRemoveAcpAgent {
        id: String,
    },
    ConnectAddRemote(RemoteHostConfig),
    ConnectRemoveRemote {
        id: String,
    },
    ConnectSetRemoteMode {
        id: String,
        mode: RemoteAccessMode,
    },
    TestRemote {
        id: String,
    },
    ShowConnect {
        section: ConnectSection,
    },
    WebSearch(commands::SearchCommand),
    /// Check for updates or apply a confirmed self-update (`/update`, `/upgrade`).
    SelfUpdate(commands::UpdateCommand),
    /// Clear the runtime conversation history for this session.
    ClearConversation,
    /// Update the active permission policy (base mode + per-tool overrides).
    SetPermissionPolicy(PermissionPolicy),
    /// Update the active reasoning / thinking effort level (`/effort`).
    SetEffort(meh_core::ReasoningEffort),
    /// Notify the runtime when the active `provider_id:model_id` selection changes.
    SelectModel {
        provider_id: String,
        model_id: String,
    },
    /// Refresh non-secret metadata for active & persistent secrets.
    RefreshSecrets,
    /// Store a temporary or persistent secret directly from `/secrets`.
    SaveSecret(SecretSubmission),
    /// Delete a secret from session memory and persistent credential store.
    DeleteSecret {
        name: String,
    },
    /// Reload and/or validate `config.toml` (global + project) without losing the session.
    ReloadConfig {
        validate_only: bool,
    },
    /// Interrupt the currently running model/tool turn immediately.
    Interrupt,
    ShowSkills {
        reload: bool,
    },
    ShowContext,
    /// One-shot `/status` card: model, permissions, effort, tools, git, session cost, quota.
    ShowStatus,
    CompactConversation,
    ShowMcp,
    ShowAcp,
    ShowAgents,
    /// Launch a background subagent tracked by the live registry (`/agents`).
    RunSubagent {
        provider_id: String,
        model_id: Option<String>,
        prompt: String,
        /// Role label (defaults to `"subagent"` when `None`).
        role: Option<String>,
        /// Run inside an isolated `git worktree` under `.meh/worktrees/`.
        worktree: bool,
    },
    /// Cooperatively cancel a running subagent by id (`sa-N`).
    CancelSubagent {
        id: String,
    },
    /// Drop a finished subagent entry from the registry.
    RemoveSubagent {
        id: String,
    },
    /// Append a completed subagent's output to the model conversation context.
    InsertSubagentResult {
        id: String,
    },
    /// Ask the runtime to push a fresh `TuiEvent::SubagentsUpdated` snapshot.
    RefreshSubagents,
    /// Spawn a background shell command (`/shells run`, `!&<cmd>`). The runtime gates it
    /// through the `shell` permission rule (Allow / Ask approval card / Deny).
    RunShell {
        command: String,
    },
    /// Run a shell escape (`!<cmd>`) inline in the workspace and echo its output into the
    /// timeline without an LLM turn. Gated by the same `shell` permission rule as `RunShell`.
    RunInlineShell {
        command: String,
    },
    /// Write a line to a background shell's stdin.
    ShellInput {
        id: String,
        input: String,
    },
    /// Terminate a running/waiting background shell.
    KillShell {
        id: String,
    },
    /// Drop a finished background shell entry.
    RemoveShell {
        id: String,
    },
    /// Ask the runtime to push a fresh `TuiEvent::ShellsUpdated` snapshot.
    RefreshShells,
    ShowGoals,
    RecordExternalTicket {
        provider_id: String,
        label: String,
        note: String,
    },
    ShowDiff,
    Undo,
    StartGoal {
        objective: String,
        verification: String,
    },
    ResumeGoal {
        id: String,
    },
    RefreshSessions,
    SendSession {
        id: String,
        text: String,
    },
    RefreshUsage,
    UseResetTicket {
        provider_id: String,
        ticket_id: String,
    },
    InspectSession(String),
    LoginTemplate(usize),
    /// Completion of an OAuth attempt started by the application worker.
    OAuthFinished(Result<(), String>),
    RegisterProvider(LoginSubmission),
    /// Apply an already-persisted, edited effective config to the live session (settings or
    /// provider enable/edit/remove from `/config` & `/providers`) without restarting `meh`.
    ApplyConfig(AppliedConfig),
    Complete {
        provider_id: String,
        model_id: String,
        prompt: String,
    },
}

/// Effective config snapshot carried by [`DashboardAction::ApplyConfig`].
/// Equality compares the full debug representation (sufficient for action-queue tests).
#[derive(Debug, Clone)]
pub struct AppliedConfig(pub Box<AppConfig>);

impl AppliedConfig {
    pub fn new(config: AppConfig) -> Self {
        Self(Box::new(config))
    }
}

impl PartialEq for AppliedConfig {
    fn eq(&self, other: &Self) -> bool {
        format!("{:?}", self.0) == format!("{:?}", other.0)
    }
}

impl Eq for AppliedConfig {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub same_project: bool,
    pub is_current: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageMeta {
    pub fetched_at_unix: Option<i64>,
    pub stale: bool,
    pub error: Option<String>,
    pub backoff_until_unix: Option<i64>,
}

/// Fresh snapshots from the application. No data is invented by the view.
#[derive(Debug, Clone, Default)]
pub struct DashboardData {
    pub statuses: HashMap<String, ProviderStatus>,
    pub startup: HashMap<String, StartupProviderState>,
    pub models: HashMap<String, Vec<ModelInfo>>,
    pub usage: Vec<UsageSnapshot>,
    pub usage_meta: HashMap<String, UsageMeta>,
    pub reset_events: Vec<ResetEvent>,
    pub history: HistorySummary,
    pub history_models: Vec<meh_storage::ModelStats>,
    pub history_daily: Vec<meh_storage::DailyUsagePoint>,
}

/// A single row rendered in the `/model` categorized picker.
#[derive(Debug, Clone)]
pub enum ModelPickerRow {
    Category {
        provider_id: String,
        display_name: String,
        kind_label: &'static str,
        status: String,
        enabled: bool,
        model_count: usize,
    },
    Model {
        provider_id: String,
        provider_kind: ProviderKind,
        provider_enabled: bool,
        model: ModelInfo,
        is_active: bool,
    },
}

#[derive(Default)]
pub struct DashboardState {
    pub statuses: HashMap<String, ProviderStatus>,
    pub startup: HashMap<String, StartupProviderState>,
    pub models: HashMap<String, Vec<ModelInfo>>,
    pub usage: Vec<UsageSnapshot>,
    pub usage_meta: HashMap<String, UsageMeta>,
    pub reset_events: Vec<ResetEvent>,
    pub history: HistorySummary,
    pub history_models: Vec<meh_storage::ModelStats>,
    pub history_daily: Vec<meh_storage::DailyUsagePoint>,
    pub actions: VecDeque<DashboardAction>,
    pub selected_provider: usize,
    pub selected_model: usize,
    /// In `/providers`, `false` focuses the provider list and `true` focuses its model list.
    pub providers_focus_models: bool,
    pub selected_session: usize,
    pub history_scroll: u16,
    pub usage_tab: usize,
    pub usage_scroll: u16,
    pub log_filter: usize,
    pub selected_ticket: usize,
    pub confirm_ticket: bool,
    pub login_template: usize,
    pub login_form: Option<LoginSubmission>,
    pub login_field: usize,
    pub login_error: Option<String>,
    pub login_pending: bool,
    /// Local CLI detection shown in `/login`; set when the modal opens, never per frame.
    pub cli_availability: Option<crate::cli_detect::CliAvailability>,
    pub sessions: Vec<SessionInfo>,
    pub selected_remote_session: usize,
    pub session_message: Option<String>,
    /// `/model` picker state.
    pub model_picker_index: usize,
    pub model_filter: String,
    pub model_picker_error: Option<String>,
    /// `/permissions` modal state (`0` = Standard, `1` = Advanced).
    pub permissions_tab: usize,
    pub permissions_draft: PermissionPolicy,
    pub permissions_mode_cursor: usize,
    pub permissions_tool_cursor: usize,
    /// When `Some(val)`, the user is actively editing the selected tool's override rule.
    pub permissions_editing_tool: Option<meh_core::ToolPermissionOverride>,
    pub permissions_error: Option<String>,
    /// `/help` interactive command launcher cursor.
    pub help_selected: usize,
    /// `/secrets` vault modal state.
    pub secrets: Vec<SecretMetadata>,
    pub selected_secret: usize,
    pub secret_form: Option<SecretSubmission>,
    pub secret_field: usize,
    pub secret_error: Option<String>,
    pub confirm_delete_secret: bool,
    pub provider_edit_form: Option<ProviderEditForm>,
    pub confirm_delete_provider: bool,
    pub providers_error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ProviderEditForm {
    pub id: String,
    pub field: usize,
    pub display_name: String,
    pub base_url: String,
    pub default_model: String,
}

impl DashboardState {
    pub fn update(&mut self, data: DashboardData) {
        self.statuses = data.statuses;
        self.startup = data.startup;
        self.models = data.models;
        self.usage = data.usage;
        self.usage_meta = data.usage_meta;
        self.reset_events = data.reset_events;
        self.history = data.history;
        self.history_models = data.history_models;
        self.history_daily = data.history_daily;
        self.selected_ticket = self
            .selected_ticket
            .min(eligible_tickets(self).len().saturating_sub(1));
        // A stale confirmation must never execute against a refreshed list.
        self.confirm_ticket = false;
    }
}

pub const FILTERS: [Option<ResetEventKind>; 6] = [
    None,
    Some(ResetEventKind::ManualTicket),
    Some(ResetEventKind::Scheduled5h),
    Some(ResetEventKind::Scheduled1w),
    Some(ResetEventKind::Scheduled1m),
    Some(ResetEventKind::SpecialDetected),
];
pub const TEMPLATES: [&str; 10] = [
    "OpenAI compatible",
    "Anthropic compatible",
    "Claude CLI/SDK",
    "ChatGPT OAuth",
    "Codex CLI",
    "Grok",
    "Gemini",
    "ACP",
    "Custom CLI",
    "OpenCode CLI",
];

pub fn template_provider_kind(template: usize) -> ProviderKind {
    match template {
        0 => ProviderKind::OpenAiCompat,
        1 => ProviderKind::AnthropicCompat,
        2 => ProviderKind::ClaudeCli,
        3 => ProviderKind::ChatGptOAuth,
        4 => ProviderKind::CodexCli,
        9 => ProviderKind::OpenCodeCli,
        5 => ProviderKind::Grok,
        6 => ProviderKind::Gemini,
        7 => ProviderKind::AcpAgent,
        _ => ProviderKind::CustomCli,
    }
}

/// Whether a `/login` template has an API key field (OpenAI/Anthropic-compatible, Grok, Gemini).
pub fn login_has_api_key(template: usize) -> bool {
    matches!(template, 0 | 1 | 5 | 6)
}

/// A `/login` form prefilled with an unused provider ID and the template's suggested model.
pub fn new_login_form(template: usize, config: &AppConfig) -> LoginSubmission {
    let base = match template {
        0 => "openai",
        1 => "anthropic",
        2 => "claude",
        4 => "codex",
        5 => "grok",
        6 => "gemini",
        7 => "acp",
        9 => "opencode",
        _ => "cli",
    };
    let taken = |id: &str| config.providers.iter().any(|p| p.id == id);
    let id = (1..)
        .map(|n| {
            if n == 1 {
                base.to_string()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|id| !taken(id))
        .expect("unbounded candidates");
    let mut form = LoginSubmission::default();
    form.template = template;
    form.id = id;
    form.model = login_model_suggestion(template, "").unwrap_or_default();
    form
}

/// Suggest the best matching model ID for `/login`'s Default model field.
pub fn login_model_suggestion(template: usize, input: &str) -> Option<String> {
    let models = default_models_for_kind(template_provider_kind(template));
    if models.is_empty() {
        return None;
    }
    let q = input.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(models[0].id.clone());
    }
    models
        .iter()
        .find(|m| m.id.to_ascii_lowercase().starts_with(&q) && m.id.to_ascii_lowercase() != q)
        .or_else(|| {
            models
                .iter()
                .find(|m| m.id.to_ascii_lowercase().contains(&q) && m.id.to_ascii_lowercase() != q)
        })
        .map(|m| m.id.clone())
}

/// Effective list of models for a provider: live discovered models (enriched with catalog metadata),
/// or the configured default plus well-known defaults for that provider kind when not yet discovered.
pub fn catalog_models_for_provider(
    provider: &ProviderConfig,
    discovered: Option<&[ModelInfo]>,
) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = match discovered {
        Some(models) if !models.is_empty() => {
            models.iter().cloned().map(enrich_model_info).collect()
        }
        _ => default_models_for_kind(provider.kind),
    };
    if let Some(default_id) = provider
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        if !out.iter().any(|m| m.id == default_id) {
            out.insert(0, model_info(default_id));
        }
    }
    out
}

pub fn provider_status_label(d: &DashboardState, provider: &ProviderConfig) -> String {
    if !provider.enabled {
        return "Disabled".into();
    }
    if matches!(
        d.startup.get(&provider.id),
        Some(StartupProviderState::RecoveredSinceLastSession { .. })
    ) {
        return "Recovered".into();
    }
    match d.statuses.get(&provider.id) {
        Some(ProviderStatus::Ready) => "Ready".into(),
        Some(ProviderStatus::RateLimited { .. }) => "RateLimited".into(),
        Some(ProviderStatus::AuthExpired { .. }) => "AuthExpired".into(),
        Some(ProviderStatus::Offline { .. }) => "Offline".into(),
        Some(ProviderStatus::Disabled) => "Disabled".into(),
        None => "Unknown".into(),
    }
}

/// Build the categorized rows displayed in `/model`, filtered by `state.dashboard.model_filter`.
pub fn model_picker_rows(state: &AppState) -> Vec<ModelPickerRow> {
    let query = state.dashboard.model_filter.trim().to_ascii_lowercase();
    let active = state.config.active_model_ref();
    let mut rows = Vec::new();
    for provider in &state.config.providers {
        let models = catalog_models_for_provider(
            provider,
            state.dashboard.models.get(&provider.id).map(Vec::as_slice),
        );
        let filtered: Vec<ModelInfo> = models
            .into_iter()
            .filter(|m| {
                if query.is_empty() {
                    return true;
                }
                let full_ref = format_model_ref(&provider.id, &m.id).to_ascii_lowercase();
                full_ref.contains(&query)
                    || provider.display_name.to_ascii_lowercase().contains(&query)
                    || m.display_name
                        .as_deref()
                        .is_some_and(|name| name.to_ascii_lowercase().contains(&query))
                    || m.summary
                        .as_deref()
                        .is_some_and(|s| s.to_ascii_lowercase().contains(&query))
            })
            .collect();
        if filtered.is_empty() {
            continue;
        }
        rows.push(ModelPickerRow::Category {
            provider_id: provider.id.clone(),
            display_name: provider.display_name.clone(),
            kind_label: provider.kind.label(),
            status: provider_status_label(&state.dashboard, provider),
            enabled: provider.enabled,
            model_count: filtered.len(),
        });
        for model in filtered {
            let is_active = active
                .as_ref()
                .is_some_and(|a| a.provider_id == provider.id && a.model_id == model.id);
            rows.push(ModelPickerRow::Model {
                provider_id: provider.id.clone(),
                provider_kind: provider.kind,
                provider_enabled: provider.enabled,
                model,
                is_active,
            });
        }
    }
    rows
}

/// Indices into `rows` that are selectable `ModelPickerRow::Model` items.
pub fn selectable_model_indices(rows: &[ModelPickerRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(idx, row)| matches!(row, ModelPickerRow::Model { .. }).then_some(idx))
        .collect()
}

pub fn init_model_picker(app: &mut AppState) {
    app.dashboard.model_filter.clear();
    app.dashboard.model_picker_error = None;
    let rows = model_picker_rows(app);
    let selectable = selectable_model_indices(&rows);
    let active_pos = selectable.iter().position(|&row_idx| {
        matches!(
            rows.get(row_idx),
            Some(ModelPickerRow::Model {
                is_active: true,
                ..
            })
        )
    });
    app.dashboard.model_picker_index = active_pos.unwrap_or(0);
}

pub fn init_permissions_modal(app: &mut AppState) {
    let policy = app.config.effective_permissions();
    app.dashboard.permissions_tab = 0;
    app.dashboard.permissions_mode_cursor = PermissionMode::ALL
        .iter()
        .position(|&m| m == policy.mode)
        .unwrap_or(0);
    app.dashboard.permissions_tool_cursor = 0;
    app.dashboard.permissions_editing_tool = None;
    app.dashboard.permissions_draft = policy;
    app.dashboard.permissions_error = None;
}

/// The text input that has focus in a dashboard modal, if any. Focusing it for an edit
/// (paste, Ctrl+U, Ctrl+W) clears the form's stale error.
pub(crate) fn text_field(app: &mut AppState) -> Option<&mut String> {
    let d = &mut app.dashboard;
    match app.modal {
        ActiveModal::Login if !d.login_pending => {
            let form = d.login_form.as_mut()?;
            d.login_error = None;
            Some(match d.login_field {
                0 => &mut form.id,
                1 => &mut form.endpoint,
                2 => &mut form.model,
                _ => &mut form.secret,
            })
        }
        ActiveModal::Secrets => {
            let form = d.secret_form.as_mut()?;
            d.secret_error = None;
            match d.secret_field {
                0 => Some(&mut form.name),
                1 => Some(&mut form.value),
                4 => Some(&mut form.prompt),
                _ => None,
            }
        }
        ActiveModal::Providers => {
            let form = d.provider_edit_form.as_mut()?;
            d.providers_error = None;
            Some(match form.field {
                0 => &mut form.display_name,
                1 => &mut form.base_url,
                _ => &mut form.default_model,
            })
        }
        ActiveModal::Models => {
            d.model_picker_index = 0;
            d.model_picker_error = None;
            Some(&mut d.model_filter)
        }
        ActiveModal::Sessions => d.session_message.as_mut(),
        _ => None,
    }
}

pub(crate) fn handle_key(app: &mut AppState, key: KeyCode) {
    if key == KeyCode::Esc {
        if app.modal == ActiveModal::Models && !app.dashboard.model_filter.is_empty() {
            app.dashboard.model_filter.clear();
            app.dashboard.model_picker_index = 0;
            app.dashboard.model_picker_error = None;
            return;
        }
        let d = &mut app.dashboard;
        if app.modal == ActiveModal::Permissions && d.permissions_editing_tool.is_some() {
            d.permissions_editing_tool = None;
            return;
        }
        if app.modal == ActiveModal::Providers && d.providers_focus_models {
            d.providers_focus_models = false;
            return;
        }
        if app.modal == ActiveModal::Providers
            && (d.provider_edit_form.is_some() || d.confirm_delete_provider)
        {
            d.provider_edit_form = None;
            d.confirm_delete_provider = false;
            return;
        }
        if app.modal == ActiveModal::Sessions && d.session_message.is_some() {
            d.session_message = None;
            return;
        }
        if app.modal == ActiveModal::Login && d.login_pending {
            return;
        }
        if d.confirm_ticket {
            d.confirm_ticket = false;
        } else if app.modal == ActiveModal::Secrets && d.confirm_delete_secret {
            d.confirm_delete_secret = false;
        } else if app.modal == ActiveModal::Secrets && d.secret_form.is_some() {
            d.secret_form = None;
            d.secret_error = None;
        } else if app.modal == ActiveModal::Login && d.login_form.is_some() && !d.login_pending {
            d.login_form = None;
            d.login_error = None;
        } else {
            app.modal = ActiveModal::None;
        }
        return;
    }

    match app.modal {
        ActiveModal::Connect => crate::connect_modal::handle_key(app, key),
        ActiveModal::Models => handle_models_key(app, key),
        ActiveModal::Permissions => handle_permissions_key(app, key),
        ActiveModal::Secrets => handle_secrets_key(app, key),
        ActiveModal::Help => handle_help_key(app, key),
        ActiveModal::Providers => handle_providers_key(app, key),
        ActiveModal::Usage => {
            let d = &mut app.dashboard;
            if d.confirm_ticket {
                if key == KeyCode::Enter {
                    if let Some((provider_id, ticket_id)) =
                        eligible_tickets(d).get(d.selected_ticket).cloned()
                    {
                        d.actions.push_back(DashboardAction::UseResetTicket {
                            provider_id,
                            ticket_id,
                        });
                    }
                    d.confirm_ticket = false;
                }
                return;
            }
            match key {
                KeyCode::Left | KeyCode::Char('h') => d.usage_tab = 0,
                KeyCode::Right | KeyCode::Char('l') => d.usage_tab = 1,
                KeyCode::Tab => d.usage_tab = 1 - d.usage_tab,
                KeyCode::PageDown => d.usage_scroll = d.usage_scroll.saturating_add(8),
                KeyCode::PageUp => d.usage_scroll = d.usage_scroll.saturating_sub(8),
                KeyCode::Home => d.usage_scroll = 0,
                KeyCode::End => d.usage_scroll = u16::MAX,
                KeyCode::Char('R') => d.actions.push_back(DashboardAction::RefreshUsage),
                KeyCode::Char('r') | KeyCode::Enter
                    if d.usage_tab == 0 && !eligible_tickets(d).is_empty() =>
                {
                    d.confirm_ticket = true
                }
                KeyCode::Up | KeyCode::Char('k') if d.usage_tab == 0 => {
                    d.selected_ticket = d.selected_ticket.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') if d.usage_tab == 0 => {
                    d.selected_ticket =
                        (d.selected_ticket + 1).min(eligible_tickets(d).len().saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') if d.usage_tab == 1 => {
                    d.log_filter = d.log_filter.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') if d.usage_tab == 1 => {
                    d.log_filter = (d.log_filter + 1).min(FILTERS.len() - 1)
                }
                _ => {}
            }
        }
        ActiveModal::History => {
            let d = &mut app.dashboard;
            match key {
                KeyCode::PageUp => d.history_scroll = d.history_scroll.saturating_sub(8),
                KeyCode::PageDown => {
                    let rows = 7usize
                        .saturating_add(d.history.by_provider.len())
                        .saturating_add(d.history_models.len().max(1))
                        .saturating_add(d.history.recent_sessions.len());
                    d.history_scroll = d
                        .history_scroll
                        .saturating_add(8)
                        .min(rows.saturating_sub(1).min(u16::MAX as usize) as u16);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    d.selected_session = d.selected_session.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    d.selected_session = (d.selected_session + 1)
                        .min(d.history.recent_sessions.len().saturating_sub(1))
                }
                KeyCode::Enter => {
                    if let Some(session) = d.history.recent_sessions.get(d.selected_session) {
                        d.actions
                            .push_back(DashboardAction::InspectSession(session.id.clone()));
                    }
                }
                _ => {}
            }
        }
        ActiveModal::Sessions => {
            let d = &mut app.dashboard;
            if let Some(message) = &mut d.session_message {
                match key {
                    KeyCode::Backspace => {
                        message.pop();
                    }
                    KeyCode::Char(c) if !c.is_control() => message.push(c),
                    KeyCode::Enter => {
                        if let Some(selected) = d.sessions.get(d.selected_remote_session) {
                            if !selected.is_current && !message.trim().is_empty() {
                                d.actions.push_back(DashboardAction::SendSession {
                                    id: selected.id.clone(),
                                    text: std::mem::take(message),
                                });
                                d.session_message = None;
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                match key {
                    KeyCode::Up | KeyCode::Char('k') => {
                        d.selected_remote_session = d.selected_remote_session.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        d.selected_remote_session =
                            (d.selected_remote_session + 1).min(d.sessions.len().saturating_sub(1))
                    }
                    KeyCode::Char('r') => d.actions.push_back(DashboardAction::RefreshSessions),
                    KeyCode::Enter | KeyCode::Char('m')
                        if d.sessions
                            .get(d.selected_remote_session)
                            .is_some_and(|s| !s.is_current) =>
                    {
                        d.session_message = Some(String::new());
                    }
                    _ => {}
                }
            }
        }
        ActiveModal::Login if app.dashboard.login_form.is_some() => {
            let d = &mut app.dashboard;
            if d.login_pending {
                return;
            }
            let form = d.login_form.as_mut().expect("form exists");
            let fields = if login_has_api_key(form.template) {
                4
            } else {
                3
            };
            match key {
                KeyCode::Up | KeyCode::BackTab => {
                    d.login_field = (d.login_field + fields - 1) % fields
                }
                KeyCode::Down | KeyCode::Tab => d.login_field = (d.login_field + 1) % fields,
                KeyCode::Right if d.login_field == 2 => {
                    if let Some(suggestion) = login_model_suggestion(form.template, &form.model) {
                        form.model = suggestion;
                    }
                }
                KeyCode::Backspace => {
                    match d.login_field {
                        0 => &mut form.id,
                        1 => &mut form.endpoint,
                        2 => &mut form.model,
                        _ => &mut form.secret,
                    }
                    .pop();
                }
                KeyCode::Char(c) if !c.is_control() => {
                    match d.login_field {
                        0 => &mut form.id,
                        1 => &mut form.endpoint,
                        2 => &mut form.model,
                        _ => &mut form.secret,
                    }
                    .push(c);
                }
                KeyCode::Enter => {
                    if form.id.is_empty()
                        || !form
                            .id
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    {
                        d.login_error =
                            Some("ID must contain only ASCII letters, digits, - or _.".into());
                    } else if app.config.providers.iter().any(|p| p.id == form.id) {
                        d.login_error = Some("A provider with this ID already exists.".into());
                    } else if matches!(form.template, 7 | 8) && form.endpoint.trim().is_empty() {
                        d.login_error = Some(
                            if form.template == 7 {
                                "An agent command is required."
                            } else {
                                "A CLI command is required."
                            }
                            .into(),
                        );
                    } else {
                        d.login_error = None;
                        d.login_pending = true;
                        // The key stays in the form so a failed probe can be retried without
                        // re-pasting; the form is zeroized on drop once it closes.
                        d.actions
                            .push_back(DashboardAction::RegisterProvider(form.clone()));
                    }
                }
                _ => {}
            }
        }
        ActiveModal::Login => {
            let d = &mut app.dashboard;
            match key {
                KeyCode::Up | KeyCode::Char('k') => {
                    d.login_template = d.login_template.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    d.login_template = (d.login_template + 1).min(TEMPLATES.len() - 1)
                }
                KeyCode::Enter => {
                    if matches!(d.login_template, 0 | 1 | 2 | 4 | 5 | 6 | 7 | 8 | 9) {
                        let form = new_login_form(d.login_template, &app.config);
                        // API templates open on the key field: paste + Enter is the common path.
                        d.login_field = if login_has_api_key(form.template) {
                            3
                        } else {
                            0
                        };
                        d.login_error = None;
                        d.login_form = Some(form);
                    } else {
                        d.actions
                            .push_back(DashboardAction::LoginTemplate(d.login_template));
                        if d.login_template == 3 {
                            app.modal = ActiveModal::None;
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn handle_models_key(app: &mut AppState, key: KeyCode) {
    let rows = model_picker_rows(app);
    let selectable = selectable_model_indices(&rows);
    let max_idx = selectable.len().saturating_sub(1);
    app.dashboard.model_picker_index = app.dashboard.model_picker_index.min(max_idx);

    match key {
        KeyCode::Up => {
            app.dashboard.model_picker_index = app.dashboard.model_picker_index.saturating_sub(1);
            app.dashboard.model_picker_error = None;
        }
        KeyCode::Down => {
            app.dashboard.model_picker_index = (app.dashboard.model_picker_index + 1).min(max_idx);
            app.dashboard.model_picker_error = None;
        }
        KeyCode::PageUp => {
            app.dashboard.model_picker_index = app.dashboard.model_picker_index.saturating_sub(8);
            app.dashboard.model_picker_error = None;
        }
        KeyCode::PageDown => {
            app.dashboard.model_picker_index = (app.dashboard.model_picker_index + 8).min(max_idx);
            app.dashboard.model_picker_error = None;
        }
        KeyCode::Home => {
            app.dashboard.model_picker_index = 0;
            app.dashboard.model_picker_error = None;
        }
        KeyCode::End => {
            app.dashboard.model_picker_index = max_idx;
            app.dashboard.model_picker_error = None;
        }
        KeyCode::Backspace => {
            app.dashboard.model_filter.pop();
            app.dashboard.model_picker_index = 0;
            app.dashboard.model_picker_error = None;
        }
        KeyCode::Char(c) if !c.is_control() => {
            app.dashboard.model_filter.push(c);
            app.dashboard.model_picker_index = 0;
            app.dashboard.model_picker_error = None;
        }
        KeyCode::Enter => {
            let Some(&row_idx) = selectable.get(app.dashboard.model_picker_index) else {
                return;
            };
            if let Some(ModelPickerRow::Model {
                provider_id,
                provider_enabled,
                model,
                ..
            }) = rows.get(row_idx)
            {
                if !provider_enabled {
                    app.dashboard.model_picker_error = Some(format!(
                        "Provider {provider_id} is disabled. Enable it in config first."
                    ));
                    return;
                }
                let model_ref = format_model_ref(provider_id, &model.id);
                app.config.set_active_model(provider_id, &model.id);
                let _ = app.config.save_to_path(&app.config_path);
                app.dashboard
                    .actions
                    .push_back(DashboardAction::SelectModel {
                        provider_id: provider_id.clone(),
                        model_id: model.id.clone(),
                    });
                app.timeline.push(crate::TimelineEntry::System(format!(
                    "Model set to {model_ref}."
                )));
                app.dashboard.model_picker_error = None;
                app.modal = ActiveModal::None;
            }
        }
        _ => {}
    }
}

fn apply_permissions_policy(app: &mut AppState, policy: PermissionPolicy, close_modal: bool) {
    let badge = policy.display_badge();
    let mut updated = app.config.clone();
    updated.set_permissions(policy.clone());
    let save_note = match updated.save_to_path(&app.config_path) {
        Ok(()) => None,
        Err(error) => Some(format!("(applied live; could not save config: {error})")),
    };
    app.config.set_permissions(policy.clone());
    app.dashboard
        .actions
        .push_back(DashboardAction::SetPermissionPolicy(app.runtime_policy()));
    let message = match save_note {
        Some(note) => format!("Permissions set to {badge} {note}"),
        None => format!("Permissions set to {badge}."),
    };
    app.timeline.push(crate::TimelineEntry::System(message));
    app.dashboard.permissions_error = None;
    if close_modal {
        app.modal = ActiveModal::None;
    }
}

fn handle_providers_key(app: &mut AppState, key: KeyCode) {
    if app.dashboard.confirm_delete_provider {
        app.dashboard.confirm_delete_provider = false;
        if matches!(key, KeyCode::Char('d') | KeyCode::Enter) {
            if let Some(p) = app.config.providers.get(app.dashboard.selected_provider) {
                let change = meh_config::ProviderChange::Remove { id: p.id.clone() };
                if let Err(e) = meh_config::apply_provider_change(
                    &app.config_path,
                    app.project_root.as_deref(),
                    &change,
                ) {
                    app.dashboard.providers_error = Some(e.to_string());
                    return;
                }
                if let Err(e) = app.config.apply_provider_change(&change) {
                    app.dashboard.providers_error = Some(e.to_string());
                    return;
                }
                app.dashboard.selected_provider = app
                    .dashboard
                    .selected_provider
                    .min(app.config.providers.len().saturating_sub(1));
                app.dashboard.selected_model = 0;
                app.dashboard
                    .actions
                    .push_back(DashboardAction::ApplyConfig(AppliedConfig::new(
                        app.config.clone(),
                    )));
                app.dashboard.providers_error = None;
                app.timeline.push(crate::TimelineEntry::System(format!(
                    "Provider {} deleted.",
                    match &change {
                        meh_config::ProviderChange::Remove { id } => id.as_str(),
                        _ => "",
                    }
                )));
            }
        }
        return;
    }
    if app.dashboard.provider_edit_form.is_some() {
        let f = app.dashboard.provider_edit_form.as_mut().unwrap();
        match key {
            KeyCode::Tab | KeyCode::Down => f.field = (f.field + 1) % 3,
            KeyCode::BackTab | KeyCode::Up => f.field = (f.field + 2) % 3,
            KeyCode::Backspace => match f.field {
                0 => {
                    f.display_name.pop();
                }
                1 => {
                    f.base_url.pop();
                }
                _ => {
                    f.default_model.pop();
                }
            },
            KeyCode::Char(c) => match f.field {
                0 => f.display_name.push(c),
                1 => f.base_url.push(c),
                _ => f.default_model.push(c),
            },
            KeyCode::Enter => {
                let optional = |value: &str| {
                    let value = value.trim();
                    (!value.is_empty()).then(|| value.to_string())
                };
                let id = f.id.clone();
                let change = meh_config::ProviderChange::Update {
                    id: id.clone(),
                    fields: meh_config::ProviderFieldsUpdate {
                        display_name: Some(f.display_name.clone()),
                        base_url: Some(optional(&f.base_url)),
                        default_model: Some(optional(&f.default_model)),
                    },
                };
                // Validate in memory first so an invalid form stays open with its edits.
                let mut candidate = app.config.clone();
                let result = candidate.apply_provider_change(&change).and_then(|()| {
                    meh_config::apply_provider_change(
                        &app.config_path,
                        app.project_root.as_deref(),
                        &change,
                    )
                });
                if let Err(e) = result {
                    app.dashboard.providers_error = Some(e.to_string());
                    return;
                }
                app.config = candidate;
                app.dashboard.provider_edit_form = None;
                app.dashboard.providers_error = None;
                app.dashboard
                    .actions
                    .push_back(DashboardAction::ApplyConfig(AppliedConfig::new(
                        app.config.clone(),
                    )));
                app.timeline.push(crate::TimelineEntry::System(format!(
                    "Provider {id} updated."
                )));
            }
            _ => {}
        }
        return;
    }
    let d = &mut app.dashboard;
    let provider_count = app.config.providers.len();
    let model_count = app
        .config
        .providers
        .get(d.selected_provider)
        .map(|p| catalog_models_for_provider(p, d.models.get(&p.id).map(Vec::as_slice)).len())
        .unwrap_or(0);

    match key {
        KeyCode::Char('e') if !d.providers_focus_models => {
            if let Some(p) = app.config.providers.get(d.selected_provider) {
                d.providers_error = None;
                d.provider_edit_form = Some(ProviderEditForm {
                    id: p.id.clone(),
                    field: 0,
                    display_name: p.display_name.clone(),
                    base_url: p.base_url.clone().unwrap_or_default(),
                    default_model: p.default_model.clone().unwrap_or_default(),
                });
            }
        }
        KeyCode::Char('d') if !d.providers_focus_models => d.confirm_delete_provider = true,
        KeyCode::Char('a') if !d.providers_focus_models => {
            app.dashboard.login_form = None;
            app.dashboard.login_error = None;
            app.dashboard.login_field = 0;
            app.dashboard.cli_availability = Some(crate::cli_detect::detect());
            app.modal = ActiveModal::Login;
        }
        KeyCode::Char('t') if !d.providers_focus_models => {
            if let Some(p) = app.config.providers.get(d.selected_provider) {
                let p_id = p.id.clone();
                let enabled = !p.enabled;
                let change = meh_config::ProviderChange::SetEnabled {
                    id: p_id.clone(),
                    enabled,
                };
                if let Err(e) = meh_config::apply_provider_change(
                    &app.config_path,
                    app.project_root.as_deref(),
                    &change,
                ) {
                    app.dashboard.providers_error = Some(e.to_string());
                } else if let Err(e) = app.config.apply_provider_change(&change) {
                    app.dashboard.providers_error = Some(e.to_string());
                } else {
                    app.dashboard
                        .actions
                        .push_back(DashboardAction::ApplyConfig(AppliedConfig::new(
                            app.config.clone(),
                        )));
                    app.dashboard.providers_error = None;
                    app.timeline.push(crate::TimelineEntry::System(format!(
                        "Provider {} {}.",
                        p_id,
                        if enabled { "enabled" } else { "disabled" }
                    )));
                }
            }
        }
        KeyCode::Left | KeyCode::Char('h') => {
            d.providers_focus_models = false;
        }
        KeyCode::Right | KeyCode::Char('l') => {
            if model_count > 0 {
                d.providers_focus_models = true;
            }
        }
        KeyCode::Tab => {
            if d.providers_focus_models {
                d.providers_focus_models = false;
            } else if model_count > 0 {
                d.providers_focus_models = true;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if d.providers_focus_models {
                d.selected_model = d.selected_model.saturating_sub(1);
            } else {
                d.selected_provider = d.selected_provider.saturating_sub(1);
                d.selected_model = 0;
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if d.providers_focus_models {
                d.selected_model = (d.selected_model + 1).min(model_count.saturating_sub(1));
            } else {
                d.selected_provider =
                    (d.selected_provider + 1).min(provider_count.saturating_sub(1));
                d.selected_model = 0;
            }
        }
        KeyCode::PageUp => {
            if d.providers_focus_models {
                d.selected_model = d.selected_model.saturating_sub(6);
            } else {
                d.selected_provider = d.selected_provider.saturating_sub(6);
                d.selected_model = 0;
            }
        }
        KeyCode::PageDown => {
            if d.providers_focus_models {
                d.selected_model = (d.selected_model + 6).min(model_count.saturating_sub(1));
            } else {
                d.selected_provider =
                    (d.selected_provider + 6).min(provider_count.saturating_sub(1));
                d.selected_model = 0;
            }
        }
        KeyCode::Enter => {
            if !d.providers_focus_models && model_count > 0 {
                d.providers_focus_models = true;
                return;
            }
            let selected_pair = app
                .config
                .providers
                .get(d.selected_provider)
                .filter(|p| p.enabled)
                .map(|p| {
                    let models =
                        catalog_models_for_provider(p, d.models.get(&p.id).map(Vec::as_slice));
                    let model = models
                        .get(d.selected_model)
                        .map(|m| m.id.clone())
                        .or_else(|| p.default_model.clone());
                    (p.id.clone(), model)
                });
            if let Some((provider_id, model_id)) = selected_pair {
                app.config.general.default_provider = Some(provider_id.clone());
                if let Some(model_id) = model_id {
                    app.config.set_active_model(&provider_id, &model_id);
                    let _ = app.config.save_to_path(&app.config_path);
                    app.dashboard
                        .actions
                        .push_back(DashboardAction::SelectModel {
                            provider_id,
                            model_id,
                        });
                }
                app.dashboard.providers_focus_models = false;
                app.modal = ActiveModal::None;
            }
        }
        _ => {}
    }
}

fn handle_permissions_key(app: &mut AppState, key: KeyCode) {
    // Inner editing mode for a single tool rule on the Advanced tab:
    // arrow keys pick Inherit/Allow/Ask/Deny, Enter confirms & persists, Esc discards.
    if let Some(editing) = app.dashboard.permissions_editing_tool {
        match key {
            KeyCode::Left | KeyCode::Up | KeyCode::Char('h' | 'k') => {
                app.dashboard.permissions_editing_tool = Some(editing.cycle_prev());
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Char('l' | 'j' | ' ') => {
                app.dashboard.permissions_editing_tool = Some(editing.cycle_next());
            }
            KeyCode::Enter => {
                let tool = MANAGED_TOOLS[app.dashboard.permissions_tool_cursor];
                app.dashboard
                    .permissions_draft
                    .set_override_for_key(tool.key, editing);
                app.dashboard.permissions_editing_tool = None;
                let policy = app.dashboard.permissions_draft.clone();
                apply_permissions_policy(app, policy, false);
            }
            _ => {}
        }
        return;
    }

    // Top-level navigation is consistent across both tabs: Left/Right/Tab always switch tabs.
    match key {
        KeyCode::Left | KeyCode::Char('h') => {
            app.dashboard.permissions_tab = 0;
            app.dashboard.permissions_error = None;
            return;
        }
        KeyCode::Right | KeyCode::Char('l') => {
            app.dashboard.permissions_tab = 1;
            app.dashboard.permissions_error = None;
            return;
        }
        KeyCode::Tab => {
            app.dashboard.permissions_tab = 1 - app.dashboard.permissions_tab;
            app.dashboard.permissions_error = None;
            return;
        }
        _ => {}
    }

    if app.dashboard.permissions_tab == 0 {
        let d = &mut app.dashboard;
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                d.permissions_mode_cursor = d.permissions_mode_cursor.saturating_sub(1);
                d.permissions_draft.mode = PermissionMode::ALL[d.permissions_mode_cursor];
            }
            KeyCode::Down | KeyCode::Char('j') => {
                d.permissions_mode_cursor =
                    (d.permissions_mode_cursor + 1).min(PermissionMode::ALL.len() - 1);
                d.permissions_draft.mode = PermissionMode::ALL[d.permissions_mode_cursor];
            }
            KeyCode::Char(ch @ '1'..='3') => {
                let idx = (ch as usize) - ('1' as usize);
                d.permissions_mode_cursor = idx;
                d.permissions_draft.mode = PermissionMode::ALL[idx];
            }
            KeyCode::Enter => {
                let policy = d.permissions_draft.clone();
                apply_permissions_policy(app, policy, true);
            }
            _ => {}
        }
    } else {
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                app.dashboard.permissions_tool_cursor =
                    app.dashboard.permissions_tool_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                app.dashboard.permissions_tool_cursor =
                    (app.dashboard.permissions_tool_cursor + 1).min(MANAGED_TOOLS.len() - 1);
            }
            KeyCode::Enter => {
                let tool = MANAGED_TOOLS[app.dashboard.permissions_tool_cursor];
                let current = app.dashboard.permissions_draft.override_for_key(tool.key);
                app.dashboard.permissions_editing_tool = Some(current);
            }
            KeyCode::Char('r' | 'R') => {
                app.dashboard.permissions_draft.clear_overrides();
                let policy = app.dashboard.permissions_draft.clone();
                apply_permissions_policy(app, policy, false);
            }
            _ => {}
        }
    }
}

fn handle_secrets_key(app: &mut AppState, key: KeyCode) {
    let d = &mut app.dashboard;
    if let Some(form) = &mut d.secret_form {
        match key {
            KeyCode::Up | KeyCode::BackTab => d.secret_field = (d.secret_field + 4) % 5,
            KeyCode::Down | KeyCode::Tab => d.secret_field = (d.secret_field + 1) % 5,
            KeyCode::Left if d.secret_field == 2 => form.scope = form.scope.cycle_prev(),
            KeyCode::Right | KeyCode::Char(' ') if d.secret_field == 2 => {
                form.scope = form.scope.cycle_next();
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if d.secret_field == 3 => {
                form.delivery = form.delivery.toggle();
            }
            KeyCode::Backspace => match d.secret_field {
                0 => {
                    form.name.pop();
                }
                1 => {
                    form.value.pop();
                }
                4 => {
                    form.prompt.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) if !c.is_control() => match d.secret_field {
                0 => form.name.push(c),
                1 => form.value.push(c),
                4 => form.prompt.push(c),
                _ => {}
            },
            KeyCode::Enter => {
                if !validate_secret_name(&form.name) {
                    d.secret_error = Some(
                        "Name must be 1-64 ASCII letters, digits, _ or - (not starting with __)."
                            .into(),
                    );
                } else if form.value.is_empty() {
                    d.secret_error = Some("Secret value cannot be empty.".into());
                } else {
                    let mut submission = form.clone();
                    if submission.prompt.trim().is_empty() {
                        submission.prompt = "Added via /secrets".into();
                    }
                    d.actions.push_back(DashboardAction::SaveSecret(submission));
                    form.value.zeroize();
                    d.secret_form = None;
                    d.secret_error = None;
                }
            }
            _ => {}
        }
        return;
    }

    if d.confirm_delete_secret {
        if key == KeyCode::Enter {
            if let Some(secret) = d.secrets.get(d.selected_secret) {
                d.actions.push_back(DashboardAction::DeleteSecret {
                    name: secret.name.clone(),
                });
            }
            d.confirm_delete_secret = false;
        }
        return;
    }

    match key {
        KeyCode::Up | KeyCode::Char('k') => {
            d.selected_secret = d.selected_secret.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            d.selected_secret = (d.selected_secret + 1).min(d.secrets.len().saturating_sub(1));
        }
        KeyCode::Char('a' | 'A' | 'n') => {
            d.secret_field = 0;
            d.secret_error = None;
            d.secret_form = Some(SecretSubmission {
                name: String::new(),
                value: String::new(),
                scope: SecretScope::Session,
                delivery: SecretDelivery::Env,
                prompt: String::new(),
            });
        }
        KeyCode::Char('d' | 'D') | KeyCode::Delete if !d.secrets.is_empty() => {
            d.confirm_delete_secret = true;
        }
        KeyCode::Char('r' | 'R') => {
            d.actions.push_back(DashboardAction::RefreshSecrets);
        }
        _ => {}
    }
}

fn handle_help_key(app: &mut AppState, key: KeyCode) {
    let count = commands::BUILTIN_COMMANDS.len();
    match key {
        KeyCode::Up | KeyCode::Char('k') => {
            app.dashboard.help_selected = app.dashboard.help_selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.dashboard.help_selected =
                (app.dashboard.help_selected + 1).min(count.saturating_sub(1));
        }
        KeyCode::PageUp => {
            app.dashboard.help_selected = app.dashboard.help_selected.saturating_sub(8);
        }
        KeyCode::PageDown => {
            app.dashboard.help_selected =
                (app.dashboard.help_selected + 8).min(count.saturating_sub(1));
        }
        KeyCode::Enter => {
            let cmd = &commands::BUILTIN_COMMANDS[app.dashboard.help_selected.min(count - 1)];
            app.modal = ActiveModal::None;
            if matches!(cmd.name, "/goal") {
                app.input = format!("{} ", cmd.name);
                app.input_cursor = app.input.len();
                app.refresh_completion();
            } else {
                app.input = cmd.name.to_string();
                app.submit_input();
            }
        }
        _ => {}
    }
}

pub(crate) fn eligible_tickets(d: &DashboardState) -> Vec<(String, String)> {
    d.usage
        .iter()
        .flat_map(|u| {
            u.reset_tickets
                .iter()
                .filter(|t| t.eligible && t.remaining_count != Some(0))
                .map(|t| (u.provider_id.clone(), t.id.clone()))
        })
        .collect()
}
