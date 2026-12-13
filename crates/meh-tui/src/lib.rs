//! Sakura Blush TUI shell and interactive modals for Meow Harness (`meh`).

mod agents_modal;
pub mod cli_detect;
pub mod clipboard;
pub mod commands;
mod completion;
mod config_modal;
mod connect_modal;
mod connect_view;
pub mod dashboard;
pub mod file_mention;
pub mod git_info;
mod shells_modal;
mod text_input;
pub mod theme;
mod theme_modal;
#[cfg(test)]
mod theme_tests;
mod timeline;
mod view;

pub use connect_modal::{
    ConnectAgent, ConnectApp, ConnectMcpServer, ConnectMcpTarget, ConnectScope, ConnectSnapshot,
    ConnectTestResult,
};
pub use dashboard::ConnectSection;
pub use timeline::TimelineEntry;
pub use view::draw_ui;

use completion::{CompletionContext, CompletionKind, CompletionState};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
        KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use dashboard::DashboardAction;
#[cfg(not(test))]
use meh_config::global_meh_dir;
use meh_config::AppConfig;
use meh_core::{
    format_model_ref, PermissionPolicy, ResetEvent, SecretDelivery, SecretMetadata, SecretScope,
    ThemePreset,
};
use meh_providers::RecoveryAlert;
use ratatui::{backend::CrosstermBackend, layout::Rect, Terminal};
use std::{
    collections::VecDeque,
    io,
    path::PathBuf,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use theme::{ThemeSliderState, UiPalette};
use timeline::TimelineView;
use unicode_segmentation::UnicodeSegmentation;
use zeroize::Zeroize;

/// Active overlay modal in the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    Config,
    Providers,
    Models,
    Permissions,
    Secrets,
    Login,
    Sessions,
    Usage,
    History,
    ThemeSlider,
    Help,
    Agents,
    Shells,
    Connect,
}

enum CommandAction {
    Open(ActiveModal),
    Quit,
}

impl CommandAction {
    fn dispatch(command: &commands::SlashCommandDef) -> Self {
        let modal = match command.name {
            "/providers" => ActiveModal::Providers,
            "/model" => ActiveModal::Models,
            "/permissions" => ActiveModal::Permissions,
            "/secrets" => ActiveModal::Secrets,
            "/login" => ActiveModal::Login,
            "/sessions" => ActiveModal::Sessions,
            "/usage" => ActiveModal::Usage,
            "/history" => ActiveModal::History,
            "/theme" => ActiveModal::ThemeSlider,
            "/help" => ActiveModal::Help,
            "/quit" => return Self::Quit,
            _ => return Self::Open(ActiveModal::None),
        };
        Self::Open(modal)
    }
}

/// A banner shown temporarily above the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastNotification {
    pub title: String,
    pub body: String,
}

impl From<ResetEvent> for ToastNotification {
    fn from(event: ResetEvent) -> Self {
        Self {
            title: "Reset Occurred!".into(),
            body: format!(
                "{} · {} — {}",
                event.provider_id,
                event.kind.label(),
                event.note
            ),
        }
    }
}

/// User decision returned from the masked secret-entry modal.
pub enum SecretPromptResponse {
    Provided {
        value: String,
        scope: SecretScope,
        delivery: SecretDelivery,
    },
    UseStored {
        delivery: SecretDelivery,
    },
    Declined,
}

impl std::fmt::Debug for SecretPromptResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provided {
                scope, delivery, ..
            } => f
                .debug_struct("SecretPromptResponse::Provided")
                .field("value", &"[redacted]")
                .field("scope", scope)
                .field("delivery", delivery)
                .finish(),
            Self::UseStored { delivery } => f
                .debug_struct("SecretPromptResponse::UseStored")
                .field("delivery", delivery)
                .finish(),
            Self::Declined => write!(f, "SecretPromptResponse::Declined"),
        }
    }
}

impl Drop for SecretPromptResponse {
    fn drop(&mut self) {
        if let Self::Provided { value, .. } = self {
            value.zeroize();
        }
    }
}

const TOAST_DURATION: Duration = Duration::from_secs(6);

/// Updates the terminal shell can receive from a running session.
// Events are moved through an mpsc channel one at a time; boxing `AppConfig` would only churn senders.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum TuiEvent {
    WebSearchResult {
        query: String,
        text: String,
    },
    WebSearchError {
        query: String,
        message: String,
    },
    GoalHeartbeat,
    Entry(TimelineEntry),
    /// Extends the trailing assistant entry, or starts one after another entry type.
    AssistantDelta(String),
    Recovery(RecoveryAlert),
    Reset(ResetEvent),
    Dashboard(dashboard::DashboardData),
    ProviderConfigured(meh_core::ProviderConfig),
    /// A background OAuth registration completed without changing the active modal.
    OAuthProviderConfigured(meh_core::ProviderConfig),
    LoginError(String),
    Sessions(Vec<dashboard::SessionInfo>),
    Secrets(Vec<SecretMetadata>),
    ConfigReloaded(AppConfig),
    /// Theme pushed live by the agent tool/runtime (already persisted by the sender).
    ThemeUpdated(Box<meh_core::ThemeConfig>),
    ConfigValidationAlert(String),
    Activity(String),
    /// Full snapshot of background shells (`/shells`), already secret-redacted.
    ShellsUpdated(Vec<meh_core::ShellTaskInfo>),
    /// Full snapshot of live/finished subagent runs (`/agents`).
    SubagentsUpdated(Vec<meh_core::SubagentRunInfo>),
    ConnectUpdated(Box<ConnectSnapshot>),
    ConnectAcpTestResult(ConnectTestResult),
    ConnectRemoteTestResult {
        id: String,
        result: ConnectTestResult,
    },
    ConnectNotice {
        ok: bool,
        message: String,
    },
    TurnFinished {
        interrupted: bool,
    },
    SessionMessage {
        from: String,
        body: String,
    },
    SessionHandoff {
        from: String,
        summary: String,
        files: Vec<std::path::PathBuf>,
    },
    ToolApproval {
        name: String,
        arguments: String,
        reply: std::sync::mpsc::Sender<bool>,
    },
    SecretRequest {
        name: String,
        prompt: String,
        suggested_scope: SecretScope,
        delivery: SecretDelivery,
        has_stored_persistent: bool,
        reply: std::sync::mpsc::Sender<SecretPromptResponse>,
    },
}

/// Interactive TUI application state.
pub struct AppState {
    pub config: AppConfig,
    pub clipboard_copy: fn(&str) -> clipboard::CopyOutcome,
    pub config_path: PathBuf,
    pub project_root: Option<PathBuf>,
    pub working_directory: PathBuf,
    pub input: String,
    pub timeline: Vec<TimelineEntry>,
    /// Rendered rows above the newest page. Zero follows the bottom of the timeline.
    pub scroll_offset: usize,
    pub modal: ActiveModal,
    pub theme_slider: ThemeSliderState,
    config_modal: config_modal::ConfigModal,
    pub should_quit: bool,
    /// Data supplied by the application after probing providers and storage.
    pub dashboard: dashboard::DashboardState,
    /// True while a background model/tool turn is actively running.
    pub agent_busy: bool,
    pub shells: Vec<meh_core::ShellTaskInfo>,
    pub subagents: Vec<meh_core::SubagentRunInfo>,
    pub(crate) agents_ui: agents_modal::AgentsModalState,
    pub(crate) shells_ui: shells_modal::ShellsModalState,
    pub(crate) connect_ui: connect_modal::ConnectModalState,
    pub(crate) connect: ConnectSnapshot,
    pub(crate) agent_started_at: Option<Instant>,
    pub(crate) agent_status: String,
    /// Prompts queued by pressing Enter while the agent is busy.
    pub queued_prompts: VecDeque<String>,
    input_history: Vec<String>,
    history_index: Option<usize>,
    history_draft: String,
    last_ctrl_c: Option<Instant>,
    pending_approval: Option<ToolApproval>,
    /// Ctrl+O toggles full tool-card details for every card.
    pub tools_expanded: bool,
    session_allowed_tools: std::collections::BTreeSet<String>,
    pending_secret: Option<PendingSecretPrompt>,
    pending_update: Option<commands::UpdateCommand>,
    pub(crate) input_cursor: usize,
    completion: CompletionState,
    theme_error: Option<String>,
    light_terminal: bool,
    toast_queue: VecDeque<ToastNotification>,
    active_toast: Option<(ToastNotification, Instant)>,
    /// Cached current git branch for the footer; refreshed at most every [`GIT_BRANCH_REFRESH`].
    pub(crate) git_branch: Option<String>,
    pub(crate) git_branch_checked_at: Option<Instant>,
}

/// How often the footer re-reads the git branch from `.git/HEAD`.
const GIT_BRANCH_REFRESH: Duration = Duration::from_secs(5);

struct ToolApproval {
    name: String,
    arguments: String,
    reply: std::sync::mpsc::Sender<bool>,
    scroll: u16,
    selected: usize,
}

pub(crate) struct PendingSecretPrompt {
    pub name: String,
    pub prompt: String,
    pub value: String,
    pub scope: SecretScope,
    pub delivery: SecretDelivery,
    pub has_stored_persistent: bool,
    pub use_stored: bool,
    pub error: Option<String>,
    reply: std::sync::mpsc::Sender<SecretPromptResponse>,
}

impl Drop for PendingSecretPrompt {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

impl AppState {
    fn has_active_background_tasks(&self) -> bool {
        self.subagents.iter().any(|a| a.status.is_active())
            || self.shells.iter().any(|s| s.status.is_active())
    }

    pub fn new(config: AppConfig) -> Self {
        let theme_slider = ThemeSliderState::new(config.theme.clone());
        #[cfg(not(test))]
        let config_path = global_meh_dir().join("config.toml");
        #[cfg(test)]
        let config_path = {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            std::env::temp_dir().join(format!(
                "meh-tui-test-config-{}-{}.toml",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ))
        };
        Self {
            config,
            clipboard_copy: clipboard::copy_to_clipboard,
            config_path,
            project_root: if cfg!(test) {
                None
            } else {
                std::env::current_dir().ok()
            },
            working_directory: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            input: String::new(),
            timeline: Vec::new(),
            scroll_offset: 0,
            modal: ActiveModal::None,
            theme_slider,
            config_modal: config_modal::ConfigModal::default(),
            should_quit: false,
            dashboard: dashboard::DashboardState::default(),
            agent_busy: false,
            shells: Vec::new(),
            subagents: Vec::new(),
            agents_ui: agents_modal::AgentsModalState::default(),
            shells_ui: shells_modal::ShellsModalState::default(),
            connect_ui: connect_modal::ConnectModalState::default(),
            connect: ConnectSnapshot::default(),
            agent_started_at: None,
            agent_status: String::new(),
            queued_prompts: VecDeque::new(),
            input_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            last_ctrl_c: None,
            pending_approval: None,
            tools_expanded: false,
            session_allowed_tools: std::collections::BTreeSet::new(),
            pending_secret: None,
            pending_update: None,
            input_cursor: 0,
            completion: CompletionState::default(),
            theme_error: None,
            light_terminal: theme::light_background(
                &std::env::var("COLORFGBG").unwrap_or_default(),
            ),
            toast_queue: VecDeque::new(),
            active_toast: None,
            git_branch: None,
            git_branch_checked_at: None,
        }
    }

    /// Re-reads the footer's git branch at most every [`GIT_BRANCH_REFRESH`].
    ///
    /// Uses [`git_info::read_branch_fast`], which reads `.git/HEAD` without spawning git.
    /// Returns `true` when the cached branch changed so the caller can redraw. Test builds
    /// never touch the filesystem: tests set `git_branch` explicitly.
    pub(crate) fn refresh_git_branch(&mut self, now: Instant) -> bool {
        if cfg!(test) {
            return false;
        }
        if self
            .git_branch_checked_at
            .is_some_and(|at| now.saturating_duration_since(at) < GIT_BRANCH_REFRESH)
        {
            return false;
        }
        self.git_branch_checked_at = Some(now);
        let branch = git_info::read_branch_fast(&self.working_directory);
        if branch == self.git_branch {
            return false;
        }
        self.git_branch = branch;
        true
    }

    pub(crate) fn refresh_completion(&mut self) {
        let ctx = CompletionContext {
            config: &self.config,
            models: &self.dashboard.models,
            cwd: &self.working_directory,
            subagents: &self.subagents,
            shells: &self.shells,
            connect: &self.connect,
        };
        self.completion.refresh(&self.input, self.input_cursor, ctx);
    }

    pub fn submit_input(&mut self) {
        self.submit_input_inner(false);
    }

    /// Interrupt any active turn and immediately send the composer text (steer).
    pub fn steer_input(&mut self) {
        self.submit_input_inner(true);
    }

    fn submit_input_inner(&mut self, steer: bool) {
        let raw = std::mem::take(&mut self.input);
        let raw = raw.trim();
        self.input_cursor = 0;
        self.history_index = None;
        self.history_draft.clear();
        self.completion.close();
        if raw.is_empty() {
            return;
        }
        if let Some(rest) = raw.strip_prefix('!') {
            if self.input_history.last().map(String::as_str) != Some(raw) {
                self.input_history.push(raw.to_string());
            }
            // `!&cmd` → background shell (/shells); `!cmd` → inline, output in the timeline.
            let (background, command) = match rest.strip_prefix('&') {
                Some(command) => (true, command.trim()),
                None => (false, rest.trim()),
            };
            if command.is_empty() {
                self.push_usage("!<command> (inline) or !&<command> (background)");
            } else if background {
                self.dashboard.actions.push_back(DashboardAction::RunShell {
                    command: command.into(),
                });
                self.timeline.push(TimelineEntry::System(format!(
                    "Starting background shell: {command} (/shells)"
                )));
            } else {
                self.dashboard
                    .actions
                    .push_back(DashboardAction::RunInlineShell {
                        command: command.into(),
                    });
                self.timeline
                    .push(TimelineEntry::System(format!("$ {command}")));
            }
            self.scroll_offset = 0;
            return;
        }
        if self.input_history.last().map(String::as_str) != Some(raw) {
            self.input_history.push(raw.to_string());
        }

        if let Some(parsed) = commands::parse(raw) {
            self.run_builtin(raw, &parsed);
            self.scroll_offset = 0;
            return;
        }

        if self.agent_busy {
            if steer {
                self.dashboard
                    .actions
                    .push_back(dashboard::DashboardAction::Interrupt);
                self.agent_busy = false;
                self.agent_started_at = None;
                self.agent_status.clear();
            } else {
                self.queued_prompts.push_back(raw.to_string());
                self.scroll_offset = 0;
                return;
            }
        }

        self.dispatch_prompt(raw.to_string());
    }

    fn dispatch_prompt(&mut self, prompt: String) {
        self.timeline.push(TimelineEntry::User(prompt.clone()));
        let prompt = if prompt.contains('@') {
            let expanded = file_mention::expand_file_mentions(
                &prompt,
                &self.working_directory,
                file_mention::AttachmentLimits::default(),
            );
            if !expanded.attached.is_empty() {
                self.timeline.push(TimelineEntry::System(format!(
                    "Attached: {}",
                    expanded.attached.join(", ")
                )));
            }
            for (path, reason) in expanded.skipped {
                self.timeline
                    .push(TimelineEntry::System(format!("Skipped {path} ({reason})")));
            }
            expanded.text
        } else {
            prompt
        };
        if let Some(active) = self.config.active_model_ref() {
            self.agent_busy = true;
            self.agent_started_at = Some(Instant::now());
            self.agent_status = format!("Thinking ({}:{})…", active.provider_id, active.model_id);
            self.dashboard
                .actions
                .push_back(dashboard::DashboardAction::Complete {
                    provider_id: active.provider_id,
                    model_id: active.model_id,
                    prompt,
                });
        } else if self.selected_provider_index().is_some() {
            self.timeline.push(TimelineEntry::System(
                "Select a model using /model before sending a message.".into(),
            ));
        } else {
            self.timeline.push(TimelineEntry::System(
                "Configure a provider with /login before sending a message.".into(),
            ));
        }
        self.scroll_offset = 0;
    }

    fn interrupt_agent(&mut self) {
        if !self.agent_busy {
            return;
        }
        self.dashboard
            .actions
            .push_back(dashboard::DashboardAction::Interrupt);
        self.agent_busy = false;
        self.agent_started_at = None;
        self.agent_status.clear();
        if let Some(first_queued) = self.queued_prompts.pop_front() {
            if self.input.is_empty() {
                self.input = first_queued;
                self.input_cursor = self.input.len();
            }
            self.queued_prompts.clear();
        }
    }

    /// Runs a resolved built-in command. Every arm returns without queuing a prompt, so a
    /// built-in name is never sent to the provider, even when its arguments are invalid.
    fn run_builtin(&mut self, raw: &str, parsed: &commands::ParsedCommand) {
        let command = parsed.definition;
        let args = parsed.args.as_str();
        match command.name {
            "/copy" => {
                let result = commands::parse_copy_target(args).and_then(|target| {
                    let last = self.timeline.iter().rev().find_map(|entry| match entry {
                        TimelineEntry::Assistant(text) => Some(text.as_str()),
                        _ => None,
                    });
                    let text = match target {
                        commands::CopyTarget::LastReply => last.map(str::to_owned),
                        commands::CopyTarget::LastCode => Some(
                            clipboard::last_fenced_code_block(last.unwrap_or_default())
                                .ok_or("No code block in the last reply.")?,
                        ),
                        commands::CopyTarget::All => Some(
                            self.timeline
                                .iter()
                                .filter_map(|entry| match entry {
                                    TimelineEntry::User(text) => Some(format!("> {text}")),
                                    TimelineEntry::Assistant(text) => Some(text.clone()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        ),
                    };
                    text.filter(|s| !s.is_empty())
                        .ok_or_else(|| "Nothing to copy.".to_string())
                });
                match result {
                    Ok(text) => {
                        let outcome = (self.clipboard_copy)(&text);
                        let mut summary = outcome.summary();
                        if !outcome.osc52 {
                            if let Some(error) = outcome.error {
                                summary.push_str(&format!(" ({error})"));
                            }
                        }
                        self.timeline.push(TimelineEntry::System(summary));
                    }
                    Err(error) => self.timeline.push(TimelineEntry::Error(error)),
                }
            }
            "/status" => {
                self.queue_no_args(raw, args, "/status", DashboardAction::ShowStatus);
            }
            "/config" => self.run_config(args),
            "/goal" => self.run_goal(raw, args),
            "/usage" if args.is_empty() => self.open_command(command),
            "/usage" => self.run_record_ticket(raw, args),
            "/agents" => self.run_agents(raw, args),
            "/shells" => self.run_shells(raw, args),
            "/model" => self.run_model(raw, args),
            "/effort" => self.run_effort(args),
            "/permissions" => self.run_permissions(raw, args),
            "/reload" => self.run_reload(raw, args),
            "/theme" => self.run_theme(args),
            "/skills" => self.run_skills(raw, args),
            "/clear" => {
                if args.is_empty() {
                    self.timeline.clear();
                    self.timeline
                        .push(TimelineEntry::System("Conversation cleared.".into()));
                    self.dashboard
                        .actions
                        .push_back(DashboardAction::ClearConversation);
                } else {
                    self.push_usage("/clear");
                }
            }
            "/context" => {
                self.queue_no_args(raw, args, "/context", DashboardAction::ShowContext);
            }
            "/compact" => {
                self.queue_no_args(raw, args, "/compact", DashboardAction::CompactConversation)
            }
            "/search" => match commands::parse_search_args(args) {
                Ok(search) => {
                    self.timeline.push(TimelineEntry::System(format!(
                        "Searching the web for \"{}\"…",
                        search.query
                    )));
                    self.dashboard
                        .actions
                        .push_back(DashboardAction::WebSearch(search));
                }
                Err(error) => self.timeline.push(TimelineEntry::Error(error)),
            },
            "/update" => self.run_update(args),
            "/mcp" => self.queue_no_args(raw, args, "/mcp", DashboardAction::ShowMcp),
            "/acp" => self.queue_no_args(raw, args, "/acp", DashboardAction::ShowAcp),
            "/connect" => connect_modal::run_slash(self, raw, args),
            "/diff" => self.queue_no_args(raw, args, "/diff", DashboardAction::ShowDiff),
            "/undo" => self.queue_no_args(raw, args, "/undo", DashboardAction::Undo),
            "/providers" | "/login" | "/sessions" | "/history" | "/secrets" | "/help" | "/quit" => {
                if args.is_empty() {
                    self.open_command(command);
                } else {
                    self.push_usage(command.name);
                }
            }
            other => self
                .timeline
                .push(TimelineEntry::System(format!("{other} is not available."))),
        }
    }

    fn run_effort(&mut self, args: &str) {
        let trimmed = args.trim();
        if trimmed.is_empty() {
            let current = self.config.general.reasoning_effort;
            let choices = meh_core::ReasoningEffort::ALL
                .iter()
                .map(|e| {
                    let marker = if *e == current { "●" } else { "○" };
                    format!("  {marker} {:<7} — {}", e.canonical_name(), e.description())
                })
                .collect::<Vec<_>>()
                .join("\n");
            self.timeline.push(TimelineEntry::System(format!(
                "Reasoning effort: {} ({})\n{choices}\nSet with `/effort <auto|low|medium|high|max>`.",
                current.display_name(),
                current.canonical_name()
            )));
            return;
        }
        let Some(effort) = meh_core::ReasoningEffort::parse(trimmed) else {
            self.timeline.push(TimelineEntry::Error(format!(
                "Unknown effort level '{trimmed}'. Expected: auto, low, medium, high, or max."
            )));
            return;
        };
        self.config.general.reasoning_effort = effort;
        self.dashboard
            .actions
            .push_back(DashboardAction::SetEffort(effort));
        match self.config.save_to_path(&self.config_path) {
            Ok(()) => self.timeline.push(TimelineEntry::System(format!(
                "Reasoning effort set to {} ({}).",
                effort.display_name(),
                effort.canonical_name()
            ))),
            Err(err) => self.timeline.push(TimelineEntry::Error(format!(
                "Reasoning effort set for this session, but could not save config: {err}"
            ))),
        }
    }

    fn run_update(&mut self, args: &str) {
        let parsed = match commands::parse_update_args(args) {
            Ok(cmd) => cmd,
            Err(error) => {
                self.timeline.push(TimelineEntry::Error(error));
                return;
            }
        };
        if parsed.confirm_pending {
            let Some(mut pending) = self.pending_update.take() else {
                self.timeline.push(TimelineEntry::Error(
                    "No pending update to confirm. Run `/update apply` or `/update nightly` first."
                        .into(),
                ));
                return;
            };
            pending.confirmed = true;
            self.timeline.push(TimelineEntry::System(format!(
                "Updating meh ({})…",
                pending.summary()
            )));
            self.dashboard
                .actions
                .push_back(DashboardAction::SelfUpdate(pending));
            return;
        }
        if parsed.check_only {
            self.timeline.push(TimelineEntry::System(format!(
                "Checking for meh updates ({})…",
                parsed.summary()
            )));
            self.dashboard
                .actions
                .push_back(DashboardAction::SelfUpdate(parsed));
            return;
        }
        if !parsed.confirmed {
            let summary = parsed.summary();
            self.pending_update = Some(parsed);
            self.timeline.push(TimelineEntry::System(format!(
                "Ready to update meh: {summary}.\nRun `/update confirm` (or pass `--yes`) to download, verify SHA-256, and replace the binary."
            )));
            return;
        }
        self.pending_update = None;
        self.timeline.push(TimelineEntry::System(format!(
            "Updating meh ({})…",
            parsed.summary()
        )));
        self.dashboard
            .actions
            .push_back(DashboardAction::SelfUpdate(parsed));
    }

    fn run_config(&mut self, args: &str) {
        use meh_config::{find_setting, setting_specs};
        if args.trim().is_empty() {
            self.config_modal = config_modal::ConfigModal::default();
            self.modal = ActiveModal::Config;
            return;
        }
        let mut parts = args
            .splitn(3, char::is_whitespace)
            .filter(|s| !s.is_empty());
        let verb = parts.next().unwrap_or("");
        let key = parts.next();
        let value = parts.next().map(str::trim);
        let message = match (verb, key, value) {
            ("list", None, None) => setting_specs()
                .iter()
                .map(|s| {
                    let value = self.config.get_setting(s.key).unwrap_or_default();
                    format!(
                        "{}: {} = {}{}",
                        s.category.label(),
                        s.key,
                        value,
                        if value != s.default_value() { " *" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
            ("get", Some(key), None) => match find_setting(key) {
                Some(spec) => format!(
                    "{} = {} (default: {}; {}) — {}",
                    spec.key,
                    self.config.get_setting(spec.key).unwrap_or_default(),
                    spec.default_value(),
                    spec.kind.describe(),
                    spec.description
                ),
                None => format!("Unknown setting: {key}"),
            },
            ("set", Some(key), Some(value)) => {
                self.persist_config_setting(meh_config::ConfigScope::Global, key, Some(value))
            }
            ("reset", Some(key), None) => {
                self.persist_config_setting(meh_config::ConfigScope::Global, key, None)
            }
            ("validate", None, None) => {
                self.dashboard
                    .actions
                    .push_back(DashboardAction::ReloadConfig {
                        validate_only: true,
                    });
                "Validating configuration.".into()
            }
            _ => "Usage: /config list|get <key>|set <key> <value>|reset <key>|validate".into(),
        };
        self.timeline.push(TimelineEntry::System(message));
    }

    fn persist_config_setting(
        &mut self,
        scope: meh_config::ConfigScope,
        key: &str,
        value: Option<&str>,
    ) -> String {
        let Some(spec) = meh_config::find_setting(key) else {
            return format!("Unknown setting: {key}");
        };
        let result = match value {
            Some(raw) => meh_config::save_setting_to_scope(
                &self.config,
                &self.config_path,
                self.project_root.as_deref(),
                scope,
                spec.key,
                raw,
            ),
            None => meh_config::reset_setting_in_scope(
                &self.config_path,
                self.project_root.as_deref(),
                scope,
                spec.key,
            )
            .map(|()| spec.default_value()),
        };
        match result {
            Ok(canonical) => {
                let effective = AppConfig::load_merged_from_file(
                    &self.config_path,
                    self.project_root.as_deref(),
                )
                .ok()
                .and_then(|c| c.get_setting(spec.key).ok())
                .unwrap_or_else(|| canonical.clone());
                if let Err(e) = self.config.set_setting(spec.key, &effective) {
                    return e.to_string();
                }
                self.dashboard
                    .actions
                    .push_back(DashboardAction::ApplyConfig(dashboard::AppliedConfig::new(
                        self.config.clone(),
                    )));
                format!(
                    "{} = {}{}",
                    spec.key,
                    effective,
                    if effective != canonical {
                        " (project override)"
                    } else {
                        ""
                    }
                )
            }
            Err(e) => e.to_string(),
        }
    }

    fn open_command(&mut self, command: &commands::SlashCommandDef) {
        match CommandAction::dispatch(command) {
            CommandAction::Open(modal) => {
                match modal {
                    ActiveModal::Usage => {
                        self.dashboard.usage_scroll = 0;
                        self.dashboard
                            .actions
                            .push_back(DashboardAction::RefreshUsage);
                    }
                    ActiveModal::Sessions => {
                        self.dashboard
                            .actions
                            .push_back(DashboardAction::RefreshSessions);
                    }
                    ActiveModal::Secrets => {
                        self.dashboard.secret_form = None;
                        self.dashboard.secret_error = None;
                        self.dashboard
                            .actions
                            .push_back(DashboardAction::RefreshSecrets);
                    }
                    ActiveModal::Models => {
                        dashboard::init_model_picker(self);
                    }
                    ActiveModal::Permissions => {
                        dashboard::init_permissions_modal(self);
                    }
                    ActiveModal::Login => {
                        self.dashboard.cli_availability = Some(cli_detect::detect());
                    }
                    ActiveModal::ThemeSlider => {
                        self.theme_slider = ThemeSliderState::new(self.config.theme.clone());
                        self.theme_error = None;
                    }
                    _ => {}
                }
                self.modal = modal;
            }
            CommandAction::Quit => self.should_quit = true,
        }
    }

    fn run_theme(&mut self, args: &str) {
        if args.is_empty() {
            self.theme_slider = ThemeSliderState::new(self.config.theme.clone());
            self.theme_error = None;
            self.modal = ActiveModal::ThemeSlider;
            return;
        }
        let mut candidate = self.config.theme.clone();
        let note = if args == "reset" {
            candidate = meh_core::ThemeConfig::default();
            "Theme reset to default".to_string()
        } else if let Some(rest) = args.strip_prefix("set ") {
            let Some((field, value)) = rest.trim().split_once(char::is_whitespace) else {
                self.push_usage("/theme [<preset>|set <field> <value>|reset]");
                return;
            };
            let value = value.trim();
            if let Err(error) = candidate.set_field(field, value) {
                self.timeline.push(TimelineEntry::Error(error));
                return;
            }
            format!("Theme: {field} = {value}")
        } else if let Some(preset) = ThemePreset::parse(args).filter(|p| *p != ThemePreset::Custom)
        {
            candidate.apply_preset_colors(preset);
            format!("Theme set to {}.", preset.label())
        } else {
            self.push_usage("/theme [<preset>|set <field> <value>|reset]");
            return;
        };
        let mut updated = self.config.clone();
        updated.theme = candidate;
        match updated.save_to_path(&self.config_path) {
            Ok(()) => {
                self.config = updated;
                self.theme_slider = ThemeSliderState::new(self.config.theme.clone());
                self.timeline.push(TimelineEntry::System(note));
            }
            Err(error) => self.timeline.push(TimelineEntry::Error(format!(
                "Could not save theme: {error}"
            ))),
        }
    }

    fn run_goal(&mut self, raw: &str, args: &str) {
        if args.eq_ignore_ascii_case("status") {
            self.queue_action(raw, DashboardAction::ShowGoals);
            return;
        }
        if let Some(id) = args
            .strip_prefix("resume ")
            .filter(|_| !args.contains(" --verify "))
        {
            if !id.trim().is_empty() && id.split_whitespace().count() == 1 {
                self.queue_action(
                    raw,
                    DashboardAction::ResumeGoal {
                        id: id.trim().into(),
                    },
                );
            } else {
                self.push_usage("/goal resume <goal-id>");
            }
        } else if let Some((objective, verification)) = args.split_once(" --verify ") {
            if !objective.trim().is_empty() && !verification.trim().is_empty() {
                self.queue_action(
                    raw,
                    DashboardAction::StartGoal {
                        objective: objective.trim().into(),
                        verification: verification.trim().into(),
                    },
                );
            } else {
                self.push_usage("/goal <objective> --verify <command>");
            }
        } else {
            self.push_usage(
                "/goal <objective> --verify <command> | /goal resume <id> | /goal status",
            );
        }
    }

    fn run_record_ticket(&mut self, raw: &str, args: &str) {
        const USAGE: &str = "/usage record-ticket <provider-id> <ticket-label> [note]";
        let (verb, rest) = Self::split_first_word(args);
        if !verb.eq_ignore_ascii_case("record-ticket") {
            self.push_usage(&format!("/usage | {USAGE}"));
            return;
        }
        let mut parts = rest.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some(provider_id), Some(label)) => {
                let note = parts.collect::<Vec<_>>().join(" ");
                self.queue_action(
                    raw,
                    DashboardAction::RecordExternalTicket {
                        provider_id: provider_id.into(),
                        label: label.into(),
                        note,
                    },
                );
            }
            _ => self.push_usage(USAGE),
        }
    }

    fn run_agents(&mut self, raw: &str, args: &str) {
        if args.is_empty() {
            self.modal = ActiveModal::Agents;
            self.dashboard
                .actions
                .push_back(DashboardAction::RefreshSubagents);
            return;
        }
        const USAGE: &str =
            "/agents [list | run <provider>[:<model>] <prompt> | cancel <id> | show <id>]";
        let (verb, rest) = Self::split_first_word(args);
        let (target, tail) = Self::split_first_word(rest);
        let verb = verb.to_ascii_lowercase();
        match (verb.as_str(), target, tail) {
            ("list", "", "") => self.queue_action(raw, DashboardAction::ShowAgents),
            ("cancel", id, "") if !id.is_empty() => {
                self.queue_action(raw, DashboardAction::CancelSubagent { id: id.into() })
            }
            ("show", id, "") if !id.is_empty() => {
                let text = self
                    .subagents
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| format!("{s:#?}"))
                    .unwrap_or_else(|| format!("Subagent {id} not found."));
                self.timeline.push(TimelineEntry::System(text));
            }
            ("run", target, prompt) if !target.is_empty() && !prompt.is_empty() => {
                let (provider, model) = target
                    .split_once(':')
                    .map_or((target, None), |(p, m)| (p, Some(m)));
                if provider.is_empty() || model.is_some_and(str::is_empty) {
                    self.push_usage(USAGE);
                    return;
                }
                self.queue_action(
                    raw,
                    DashboardAction::RunSubagent {
                        provider_id: provider.into(),
                        model_id: model.map(str::to_string),
                        prompt: prompt.into(),
                        role: None,
                        worktree: false,
                    },
                );
            }
            _ => self.push_usage(USAGE),
        }
    }

    fn run_shells(&mut self, raw: &str, args: &str) {
        if args.is_empty() {
            self.modal = ActiveModal::Shells;
            self.dashboard
                .actions
                .push_back(DashboardAction::RefreshShells);
            return;
        }
        const USAGE: &str = "/shells [list | run <cmd> | input <id> <text> | kill <id>]";
        let (verb, rest) = Self::split_first_word(args);
        let (id, tail) = Self::split_first_word(rest);
        let verb = verb.to_ascii_lowercase();
        match (verb.as_str(), id, tail) {
            ("list", "", "") => {
                self.timeline
                    .push(TimelineEntry::System(if self.shells.is_empty() {
                        "No background shells.".into()
                    } else {
                        self.shells
                            .iter()
                            .map(|s| format!("{} · {} · {}", s.id, s.status.label(), s.command))
                            .collect::<Vec<_>>()
                            .join("\n")
                    }))
            }
            ("run", command, _) if !command.is_empty() => self.queue_action(
                raw,
                DashboardAction::RunShell {
                    command: rest.into(),
                },
            ),
            ("input", id, input) if !id.is_empty() && !input.is_empty() => self.queue_action(
                raw,
                DashboardAction::ShellInput {
                    id: id.into(),
                    input: input.into(),
                },
            ),
            ("kill", id, "") if !id.is_empty() => {
                self.queue_action(raw, DashboardAction::KillShell { id: id.into() })
            }
            _ => self.push_usage(USAGE),
        }
    }

    fn run_skills(&mut self, raw: &str, args: &str) {
        if args.is_empty() || args.eq_ignore_ascii_case("reload") {
            self.queue_action(
                raw,
                DashboardAction::ShowSkills {
                    reload: !args.is_empty(),
                },
            );
        } else {
            self.push_usage("/skills [reload]");
        }
    }

    fn run_reload(&mut self, raw: &str, args: &str) {
        if args.is_empty() {
            self.queue_action(
                raw,
                DashboardAction::ReloadConfig {
                    validate_only: false,
                },
            );
        } else if args.eq_ignore_ascii_case("validate") || args.eq_ignore_ascii_case("check") {
            self.queue_action(
                raw,
                DashboardAction::ReloadConfig {
                    validate_only: true,
                },
            );
        } else {
            self.push_usage("/reload [validate]");
        }
    }

    pub(crate) fn timeline_style(&self) -> timeline::TimelineStyle {
        let theme = &self.config.theme;
        timeline::TimelineStyle {
            density: theme.density,
            user_label: theme.user_label.clone(),
            assistant_label: theme.assistant_label.clone(),
            tools_expanded: self.tools_expanded,
        }
    }

    pub(crate) fn runtime_policy(&self) -> PermissionPolicy {
        let mut policy = self.config.effective_permissions();
        for tool in &self.session_allowed_tools {
            policy.set_override_for_key(tool, meh_core::ToolPermissionOverride::Allow);
        }
        policy
    }

    fn run_permissions(&mut self, raw: &str, args: &str) {
        if args.is_empty() {
            dashboard::init_permissions_modal(self);
            self.modal = ActiveModal::Permissions;
            return;
        }
        let parsed = if args.trim().eq_ignore_ascii_case("plan") {
            Some(PermissionPolicy::read_only_plan())
        } else {
            meh_core::PermissionMode::parse(args).map(|mode| {
                let mut policy = self.config.effective_permissions();
                policy.mode = mode;
                policy
            })
        };
        match parsed {
            Some(policy) => {
                let badge = policy.display_badge();
                self.config.set_permissions(policy.clone());
                let _ = self.config.save_to_path(&self.config_path);
                self.queue_action(
                    raw,
                    DashboardAction::SetPermissionPolicy(self.runtime_policy()),
                );
                self.timeline.push(TimelineEntry::System(format!(
                    "Permissions set to {badge}."
                )));
            }
            None => self.push_usage("/permissions [ask|auto-approve|full-access]"),
        }
    }

    fn run_model(&mut self, raw: &str, args: &str) {
        if args.is_empty() {
            dashboard::init_model_picker(self);
            self.modal = ActiveModal::Models;
            return;
        }

        let selected = self.selected_provider_index();
        // `<provider>:<model>` applies only when the prefix names a configured provider, so
        // model ids that contain a colon (for example `llama3:8b`) stay whole.
        let prefixed = args.split_once(':').and_then(|(prefix, model)| {
            self.config
                .providers
                .iter()
                .position(|provider| provider.id == prefix)
                .map(|index| (index, model.trim()))
        });
        let (index, model) = match (prefixed, selected) {
            (Some((index, _)), _) if !self.config.providers[index].enabled => {
                let id = self.config.providers[index].id.clone();
                self.timeline.push(TimelineEntry::System(format!(
                    "Provider {id} is disabled. Enable it with /providers first."
                )));
                return;
            }
            (Some(target), _) => target,
            (None, Some(index)) => (index, args),
            (None, None) => {
                self.timeline
                    .push(TimelineEntry::System("No provider configured.".into()));
                return;
            }
        };
        if model.is_empty() {
            self.push_usage("/model [<provider-id>:]<model>");
            return;
        }

        let provider_id = self.config.providers[index].id.clone();
        self.config.set_active_model(&provider_id, model);
        let _ = self.config.save_to_path(&self.config_path);
        self.dashboard
            .actions
            .push_back(DashboardAction::SelectModel {
                provider_id: provider_id.clone(),
                model_id: model.to_string(),
            });
        self.timeline.push(TimelineEntry::User(raw.to_string()));
        let model_ref = format_model_ref(&provider_id, model);
        let mut message = format!("Model set to {model_ref}.");
        let unlisted = self
            .dashboard
            .models
            .get(&provider_id)
            .is_some_and(|models| !models.is_empty() && !models.iter().any(|m| m.id == model));
        if unlisted {
            message.push_str(" (not in the provider's listed models)");
        }
        self.timeline.push(TimelineEntry::System(message));
    }

    /// Index of the default provider when it is enabled, otherwise the first enabled provider.
    fn selected_provider_index(&self) -> Option<usize> {
        self.config
            .active_model_ref()
            .and_then(|m| {
                self.config
                    .providers
                    .iter()
                    .position(|p| p.id == m.provider_id && p.enabled)
            })
            .or_else(|| {
                self.config
                    .general
                    .default_provider
                    .as_deref()
                    .and_then(|id| {
                        self.config
                            .providers
                            .iter()
                            .position(|p| p.id == id && p.enabled)
                    })
            })
            .or_else(|| self.config.providers.iter().position(|p| p.enabled))
    }

    /// Splits off the first whitespace-delimited word. The remainder is trimmed.
    fn split_first_word(input: &str) -> (&str, &str) {
        let input = input.trim();
        match input.find(char::is_whitespace) {
            Some(end) => (&input[..end], input[end..].trim()),
            None => (input, ""),
        }
    }

    /// Records the command and queues its action. Used when the command takes no arguments.
    fn queue_action(&mut self, raw: &str, action: DashboardAction) {
        self.timeline.push(TimelineEntry::User(raw.to_string()));
        self.dashboard.actions.push_back(action);
    }

    fn queue_no_args(&mut self, raw: &str, args: &str, usage: &str, action: DashboardAction) {
        if args.is_empty() {
            self.queue_action(raw, action);
        } else {
            self.push_usage(usage);
        }
    }

    fn push_usage(&mut self, usage: &str) {
        self.timeline
            .push(TimelineEntry::System(format!("Usage: {usage}")));
    }

    pub fn handle_event(&mut self, event: TuiEvent) {
        match event {
            TuiEvent::ConnectUpdated(snapshot) => connect_modal::on_snapshot(self, *snapshot),
            TuiEvent::ConnectAcpTestResult(result) => connect_modal::on_acp_result(self, result),
            TuiEvent::ConnectRemoteTestResult { id, result } => {
                connect_modal::on_remote_result(self, id, result)
            }
            TuiEvent::ConnectNotice { ok, message } => connect_modal::on_notice(self, ok, message),
            TuiEvent::GoalHeartbeat => {}
            TuiEvent::ToolApproval {
                name,
                arguments,
                reply,
            } => {
                if self.session_allowed_tools.contains(&name) {
                    let _ = reply.send(true);
                } else if self.pending_approval.is_some() {
                    let _ = reply.send(false);
                } else {
                    self.pending_approval = Some(ToolApproval {
                        name,
                        arguments,
                        reply,
                        scroll: 0,
                        selected: 0,
                    });
                }
            }
            TuiEvent::SecretRequest {
                name,
                prompt,
                suggested_scope,
                delivery,
                has_stored_persistent,
                reply,
            } => {
                if self.pending_secret.is_some() {
                    let _ = reply.send(SecretPromptResponse::Declined);
                } else {
                    self.pending_secret = Some(PendingSecretPrompt {
                        name,
                        prompt,
                        value: String::new(),
                        scope: suggested_scope,
                        delivery,
                        has_stored_persistent,
                        use_stored: has_stored_persistent,
                        error: None,
                        reply,
                    });
                }
            }
            TuiEvent::Entry(entry) => self.timeline.push(entry),
            // A system entry (not Assistant) so in-flight agent deltas never append to it.
            TuiEvent::WebSearchResult { query: _, text } => {
                self.timeline.push(TimelineEntry::System(text))
            }
            TuiEvent::WebSearchError { query, message } => self.timeline.push(
                TimelineEntry::Error(format!("Web search failed for \"{query}\": {message}")),
            ),
            TuiEvent::AssistantDelta(delta) => {
                if let Some(TimelineEntry::Assistant(text)) = self.timeline.last_mut() {
                    text.push_str(&delta);
                } else {
                    self.timeline.push(TimelineEntry::Assistant(delta));
                }
            }
            TuiEvent::Recovery(alert) => self.notify(alert.event.into()),
            TuiEvent::Reset(event) => self.notify(event.into()),
            TuiEvent::Dashboard(data) => self.dashboard.update(data),
            TuiEvent::ProviderConfigured(provider) => {
                if self.config.general.default_provider.is_none() {
                    self.config.general.default_provider = Some(provider.id.clone());
                }
                if self.config.general.default_model.is_none() {
                    if let Some(model) = &provider.default_model {
                        self.config.general.default_model =
                            Some(format_model_ref(&provider.id, model));
                    }
                }
                self.config.providers.push(provider);
                self.dashboard.login_form = None;
                self.dashboard.login_pending = false;
                self.modal = ActiveModal::None;
                self.notify(ToastNotification {
                    title: "Provider saved".into(),
                    body: "Configuration and credentials saved.".into(),
                });
            }
            TuiEvent::OAuthProviderConfigured(provider) => {
                if self.config.general.default_provider.is_none() {
                    self.config.general.default_provider = Some(provider.id.clone());
                }
                if !self.config.providers.iter().any(|p| p.id == provider.id) {
                    self.config.providers.push(provider);
                }
                self.notify(ToastNotification {
                    title: "Provider saved".into(),
                    body: "ChatGPT credentials saved.".into(),
                });
            }
            TuiEvent::LoginError(error) => {
                self.dashboard.login_pending = false;
                self.dashboard.login_error = Some(error);
            }
            TuiEvent::Sessions(sessions) => {
                self.dashboard.sessions = sessions;
                self.dashboard.selected_remote_session = self
                    .dashboard
                    .selected_remote_session
                    .min(self.dashboard.sessions.len().saturating_sub(1));
            }
            TuiEvent::Secrets(secrets) => {
                self.dashboard.secrets = secrets;
                self.dashboard.selected_secret = self
                    .dashboard
                    .selected_secret
                    .min(self.dashboard.secrets.len().saturating_sub(1));
            }
            TuiEvent::ConfigReloaded(updated) => {
                self.theme_slider = ThemeSliderState::new(updated.theme.clone());
                self.config = updated;
                self.notify(ToastNotification {
                    title: "Config reloaded".into(),
                    body: format!(
                        "{} providers · {}",
                        self.config.providers.len(),
                        self.config.effective_permissions().display_badge()
                    ),
                });
            }
            TuiEvent::ThemeUpdated(theme) => {
                let body = format!(
                    "{} · {} · {} borders",
                    theme.preset.label(),
                    theme.appearance.label(),
                    theme.border_style.label()
                );
                self.config.theme = (*theme).clone();
                self.theme_slider = ThemeSliderState::new(*theme);
                self.notify(ToastNotification {
                    title: "Theme updated".into(),
                    body,
                });
            }
            TuiEvent::ShellsUpdated(items) => {
                for item in &items {
                    if self.shells.iter().any(|old| {
                        old.id == item.id && old.status == meh_core::ShellStatus::Running
                    }) {
                        let body = match item.status {
                            meh_core::ShellStatus::Waiting => {
                                Some(format!("Shell {} waiting for input · /shells", item.id))
                            }
                            meh_core::ShellStatus::Exited(code) => {
                                Some(format!("Shell {} exited ({code})", item.id))
                            }
                            _ => None,
                        };
                        if let Some(body) = body {
                            self.notify(ToastNotification {
                                title: "Shell update".into(),
                                body,
                            });
                        }
                    }
                }
                self.shells = items;
            }
            TuiEvent::SubagentsUpdated(items) => {
                for item in &items {
                    if self
                        .subagents
                        .iter()
                        .any(|old| old.id == item.id && old.status.is_active())
                        && matches!(
                            item.status,
                            meh_core::SubagentStatus::Completed
                                | meh_core::SubagentStatus::Failed(_)
                        )
                    {
                        self.notify(ToastNotification {
                            title: "Subagent update".into(),
                            body: format!("Subagent {} {} · /agents", item.id, item.status.label()),
                        });
                    }
                }
                self.subagents = items;
            }
            TuiEvent::ConfigValidationAlert(message) => {
                self.notify(ToastNotification {
                    title: "Config validation issue".into(),
                    body: message,
                });
            }
            TuiEvent::Activity(status) => {
                self.agent_busy = true;
                if self.agent_started_at.is_none() {
                    self.agent_started_at = Some(Instant::now());
                }
                self.agent_status = status;
            }
            TuiEvent::TurnFinished { interrupted } => {
                self.agent_busy = false;
                self.agent_started_at = None;
                self.agent_status.clear();
                if !interrupted {
                    if let Some(next_prompt) = self.queued_prompts.pop_front() {
                        self.dispatch_prompt(next_prompt);
                    }
                }
            }
            TuiEvent::SessionMessage { from, body } => {
                self.timeline
                    .push(TimelineEntry::System(format!("Session {from}: {body}")));
            }
            TuiEvent::SessionHandoff {
                from,
                summary,
                files,
            } => {
                let paths = files
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.timeline.push(TimelineEntry::System(format!(
                    "Handoff from session {from}: {summary}\nFiles: {paths}"
                )));
            }
        }
    }

    pub fn notify(&mut self, toast: ToastNotification) {
        self.toast_queue.push_back(toast);
        self.update_toasts(Instant::now());
    }

    fn active_toast(&self) -> Option<&ToastNotification> {
        self.active_toast.as_ref().map(|(toast, _)| toast)
    }

    fn update_toasts(&mut self, now: Instant) -> bool {
        match self.active_toast {
            Some((_, deadline)) if now >= deadline => {
                self.dismiss_toast(now);
                true
            }
            None if !self.toast_queue.is_empty() => {
                self.dismiss_toast(now);
                true
            }
            _ => false,
        }
    }

    fn dismiss_toast(&mut self, now: Instant) {
        self.active_toast = self
            .toast_queue
            .pop_front()
            .map(|toast| (toast, now + TOAST_DURATION));
    }

    fn palette(&self) -> UiPalette {
        UiPalette::for_config(&self.config.theme, self.light_terminal)
    }

    fn cursor(&self) -> usize {
        let cursor = self.input_cursor.min(self.input.len());
        self.input
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .find(|&index| index >= cursor)
            .unwrap_or(self.input.len())
    }

    fn apply_completion(&mut self) {
        let Some(popup) = self.completion.popup.take() else {
            return;
        };
        let mut replacement = popup.replacement();
        let append_space = (popup.kind == CompletionKind::File
            && popup.range.end == self.input.len())
            || (popup.should_append_space() && popup.range.end == self.input.len());
        if append_space {
            replacement.push(' ');
        }
        self.input_cursor = popup.range.start + replacement.len();
        self.input.replace_range(popup.range.clone(), &replacement);
        self.completion.close();
        if popup.should_append_space() {
            self.refresh_completion();
        }
    }

    fn handle_secret_prompt_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let Some(prompt) = &mut self.pending_secret else {
            return;
        };
        match code {
            KeyCode::Esc => {
                if let Some(prompt) = self.pending_secret.take() {
                    let _ = prompt.reply.send(SecretPromptResponse::Declined);
                }
            }
            KeyCode::Tab => {
                prompt.use_stored = false;
                prompt.scope = prompt.scope.cycle_next();
                prompt.error = None;
            }
            KeyCode::F(2) => {
                prompt.delivery = prompt.delivery.toggle();
                prompt.error = None;
            }
            KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
                prompt.delivery = prompt.delivery.toggle();
                prompt.error = None;
            }
            KeyCode::Char('u')
                if modifiers.contains(KeyModifiers::CONTROL) && prompt.has_stored_persistent =>
            {
                prompt.use_stored = !prompt.use_stored;
                if prompt.use_stored {
                    prompt.value.zeroize();
                    prompt.value.clear();
                }
                prompt.error = None;
            }
            KeyCode::Char('v' | 'V') if modifiers.contains(KeyModifiers::CONTROL) => {
                self.paste_from_clipboard();
            }
            KeyCode::Backspace => {
                prompt.value.pop();
                prompt.error = None;
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                prompt.use_stored = false;
                prompt.value.push(c);
                prompt.error = None;
            }
            KeyCode::Enter => {
                if prompt.use_stored && prompt.value.is_empty() && prompt.has_stored_persistent {
                    if let Some(prompt) = self.pending_secret.take() {
                        let _ = prompt.reply.send(SecretPromptResponse::UseStored {
                            delivery: prompt.delivery,
                        });
                    }
                } else if prompt.value.is_empty() {
                    prompt.error = Some("Enter a secret value, or press Esc to decline.".into());
                } else if let Some(mut prompt) = self.pending_secret.take() {
                    let value = std::mem::take(&mut prompt.value);
                    let _ = prompt.reply.send(SecretPromptResponse::Provided {
                        value,
                        scope: prompt.scope,
                        delivery: prompt.delivery,
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_paste(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if let Some(prompt) = &mut self.pending_secret {
            let clean = normalized.trim();
            if !clean.is_empty() {
                prompt.use_stored = false;
                prompt.value.push_str(clean);
                prompt.error = None;
            }
            return;
        }
        if self.pending_approval.is_some() {
            return;
        }
        if self.modal != ActiveModal::None {
            if let Some(field) = self.focused_modal_field() {
                field.push_str(&text_input::single_line(&normalized));
            }
            return;
        }
        let cursor = self.cursor();
        self.input.insert_str(cursor, &normalized);
        self.input_cursor = cursor + normalized.len();
        self.history_index = None;
        self.refresh_completion();
    }

    /// The single-line text input that has focus inside the open modal, if any.
    fn focused_modal_field(&mut self) -> Option<&mut String> {
        match self.modal {
            ActiveModal::None => None,
            ActiveModal::Connect => connect_modal::text_field(self),
            ActiveModal::Config => config_modal::text_field(self),
            ActiveModal::ThemeSlider => theme_modal::text_field(self),
            ActiveModal::Agents => self.agents_ui.form.as_mut(),
            ActiveModal::Shells => {
                let ui = &mut self.shells_ui;
                match &mut ui.run_form {
                    Some(command) => Some(command),
                    None => ui.input_form.as_mut().map(|(_, input)| input),
                }
            }
            ActiveModal::Providers
            | ActiveModal::Models
            | ActiveModal::Permissions
            | ActiveModal::Secrets
            | ActiveModal::Login
            | ActiveModal::Usage
            | ActiveModal::History
            | ActiveModal::Sessions
            | ActiveModal::Help => dashboard::text_field(self),
        }
    }

    /// Ctrl/Super chords inside a modal edit the focused field and never type letters.
    fn handle_modal_chord(&mut self, c: char) {
        match c.to_ascii_lowercase() {
            'v' => self.paste_from_clipboard(),
            'u' => {
                if let Some(field) = self.focused_modal_field() {
                    field.zeroize();
                }
            }
            'w' => {
                if let Some(field) = self.focused_modal_field() {
                    text_input::delete_word(field);
                }
            }
            _ => {}
        }
    }

    /// Ctrl+V fallback for terminals that send the chord instead of a bracketed paste.
    fn paste_from_clipboard(&mut self) {
        match clipboard::read_clipboard() {
            Ok(text) if !text.is_empty() => self.handle_paste(&text),
            Ok(_) => self.notify(ToastNotification {
                title: "Clipboard empty".into(),
                body: "Nothing to paste.".into(),
            }),
            Err(error) => self.notify(ToastNotification {
                title: "Paste failed".into(),
                body: error,
            }),
        }
    }

    fn matches_chord(spec: &str, code: KeyCode, modifiers: KeyModifiers) -> bool {
        match spec.trim().to_ascii_lowercase().as_str() {
            "alt+enter" => code == KeyCode::Enter && modifiers.contains(KeyModifiers::ALT),
            "shift+enter" => code == KeyCode::Enter && modifiers.contains(KeyModifiers::SHIFT),
            "ctrl+enter" => code == KeyCode::Enter && modifiers.contains(KeyModifiers::CONTROL),
            "ctrl+j" => {
                matches!(code, KeyCode::Char('j' | 'J'))
                    && modifiers.contains(KeyModifiers::CONTROL)
            }
            "ctrl+s" => {
                matches!(code, KeyCode::Char('s' | 'S'))
                    && modifiers.contains(KeyModifiers::CONTROL)
            }
            "alt+s" => {
                matches!(code, KeyCode::Char('s' | 'S')) && modifiers.contains(KeyModifiers::ALT)
            }
            _ => false,
        }
    }

    fn is_steer_key(&self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        Self::matches_chord(&self.config.keybindings.steer_send, code, modifiers)
    }

    fn is_newline_key(&self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.is_steer_key(code, modifiers) {
            return false;
        }
        Self::matches_chord(&self.config.keybindings.newline, code, modifiers)
            || (code == KeyCode::Enter
                && (modifiers.contains(KeyModifiers::ALT)
                    || modifiers.contains(KeyModifiers::SHIFT)))
            || (matches!(code, KeyCode::Char('j' | 'J'))
                && modifiers.contains(KeyModifiers::CONTROL))
    }

    fn move_cursor_vertical(&mut self, down: bool) -> bool {
        let cursor = self.cursor();
        let lines: Vec<(usize, usize)> = {
            let mut spans = Vec::new();
            let mut start = 0usize;
            for (idx, ch) in self.input.char_indices() {
                if ch == '\n' {
                    spans.push((start, idx));
                    start = idx + 1;
                }
            }
            spans.push((start, self.input.len()));
            spans
        };
        if lines.len() <= 1 {
            return false;
        }
        let line_idx = lines
            .iter()
            .position(|&(s, e)| cursor >= s && cursor <= e)
            .unwrap_or(lines.len() - 1);
        let target_idx = if down {
            if line_idx + 1 >= lines.len() {
                return false;
            }
            line_idx + 1
        } else {
            if line_idx == 0 {
                return false;
            }
            line_idx - 1
        };
        let col_graphemes = self.input[lines[line_idx].0..cursor]
            .graphemes(true)
            .count();
        let (ts, te) = lines[target_idx];
        let target_offset = self.input[ts..te]
            .grapheme_indices(true)
            .nth(col_graphemes)
            .map_or(te, |(rel, _)| ts + rel);
        self.input_cursor = target_offset;
        true
    }

    fn browse_history(&mut self, older: bool) {
        if self.input_history.is_empty() {
            return;
        }
        if older {
            let next = match self.history_index {
                None => {
                    self.history_draft = self.input.clone();
                    self.input_history.len() - 1
                }
                Some(0) => 0,
                Some(idx) => idx - 1,
            };
            self.history_index = Some(next);
            self.input = self.input_history[next].clone();
            self.input_cursor = self.input.len();
        } else if let Some(idx) = self.history_index {
            if idx + 1 >= self.input_history.len() {
                self.history_index = None;
                self.input = std::mem::take(&mut self.history_draft);
            } else {
                let next = idx + 1;
                self.history_index = Some(next);
                self.input = self.input_history[next].clone();
            }
            self.input_cursor = self.input.len();
        }
    }

    fn line_bounds(&self, cursor: usize) -> (usize, usize) {
        let start = self.input[..cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = self.input[cursor..]
            .find('\n')
            .map_or(self.input.len(), |i| cursor + i);
        (start, end)
    }

    fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers, viewport: Rect) {
        if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
            let now = Instant::now();
            let double_press = self
                .last_ctrl_c
                .is_some_and(|prev| now.duration_since(prev) <= Duration::from_secs(2));
            self.last_ctrl_c = Some(now);
            if !double_press && self.modal == ActiveModal::None && self.pending_secret.is_none() {
                if !self.input.is_empty() {
                    self.input.clear();
                    self.input_cursor = 0;
                    self.history_index = None;
                    self.completion.close();
                    return;
                }
                if self.agent_busy {
                    self.interrupt_agent();
                    return;
                }
            }
            self.should_quit = true;
            return;
        }
        self.last_ctrl_c = None;

        if self.pending_secret.is_some() {
            self.handle_secret_prompt_key(code, modifiers);
            return;
        }

        let approval_max_scroll = view::approval_max_scroll(viewport, self);
        if let Some(approval) = &mut self.pending_approval {
            // Small steps so short previews never skip rows before the user approves.
            const APPROVAL_SCROLL_STEP: u16 = 2;
            let choice = match code {
                KeyCode::Up | KeyCode::Left | KeyCode::BackTab | KeyCode::Char('k') => {
                    approval.selected = (approval.selected + 2) % 3;
                    None
                }
                KeyCode::Down | KeyCode::Right | KeyCode::Tab | KeyCode::Char('j') => {
                    approval.selected = (approval.selected + 1) % 3;
                    None
                }
                KeyCode::PageUp => {
                    approval.scroll = approval
                        .scroll
                        .min(approval_max_scroll)
                        .saturating_sub(APPROVAL_SCROLL_STEP);
                    None
                }
                KeyCode::PageDown => {
                    approval.scroll = approval
                        .scroll
                        .saturating_add(APPROVAL_SCROLL_STEP)
                        .min(approval_max_scroll);
                    None
                }
                KeyCode::Enter => Some(approval.selected),
                KeyCode::Char('1' | 'y' | 'Y') => Some(0),
                KeyCode::Char('2' | 'a' | 'A') => Some(1),
                KeyCode::Char('3' | 'n' | 'N') | KeyCode::Esc => Some(2),
                _ => None,
            };
            if let Some(choice) = choice {
                if let Some(item) = self.pending_approval.take() {
                    if choice == 1 {
                        self.session_allowed_tools.insert(item.name.clone());
                        self.dashboard
                            .actions
                            .push_back(DashboardAction::SetPermissionPolicy(self.runtime_policy()));
                        self.timeline.push(TimelineEntry::System(format!(
                            "Allowed {} for this session.",
                            item.name
                        )));
                    }
                    let _ = item.reply.send(choice != 2);
                }
            }
            return;
        }

        // Chords such as Ctrl+V must never type a letter into a form or trigger a modal action.
        if self.modal != ActiveModal::None
            && modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            if let KeyCode::Char(c) = code {
                self.handle_modal_chord(c);
                return;
            }
        }
        match self.modal {
            ActiveModal::Connect => {
                connect_modal::handle_key(self, code);
                return;
            }
            ActiveModal::Config => {
                config_modal::handle_key(self, code);
                return;
            }
            ActiveModal::ThemeSlider => {
                self.handle_theme_key(code, modifiers);
                return;
            }
            ActiveModal::Agents => {
                agents_modal::handle_key(self, code);
                return;
            }
            ActiveModal::Shells => {
                shells_modal::handle_key(self, code);
                return;
            }
            ActiveModal::None => {}
            ActiveModal::Providers
            | ActiveModal::Models
            | ActiveModal::Permissions
            | ActiveModal::Secrets
            | ActiveModal::Login
            | ActiveModal::Usage
            | ActiveModal::History
            | ActiveModal::Sessions
            | ActiveModal::Help => {
                dashboard::handle_key(self, code);
                return;
            }
        }

        if modifiers.contains(KeyModifiers::CONTROL) && matches!(code, KeyCode::Char('t' | 'T')) {
            let effort = self.config.general.reasoning_effort.next();
            self.run_effort(effort.canonical_name());
            return;
        }

        // Ctrl+O toggles expanded tool cards; it never reaches the composer and works while busy.
        if modifiers.contains(KeyModifiers::CONTROL) && matches!(code, KeyCode::Char('o' | 'O')) {
            self.tools_expanded = !self.tools_expanded;
            return;
        }

        let is_newline = self.is_newline_key(code, modifiers);
        let is_steer = self.is_steer_key(code, modifiers);

        if let Some(popup) = &mut self.completion.popup {
            match code {
                KeyCode::Up | KeyCode::Down => {
                    popup.move_selection(code == KeyCode::Down);
                    return;
                }
                KeyCode::Tab => {
                    self.apply_completion();
                    return;
                }
                KeyCode::Enter if !is_newline && !is_steer => {
                    let current = &self.input[popup.range.clone()];
                    let replacement = popup.replacement();
                    if current != replacement {
                        self.apply_completion();
                        return;
                    }
                    self.completion.close();
                }
                KeyCode::Esc => {
                    self.completion.close();
                    return;
                }
                _ => {}
            }
        }

        if self.completion.popup.is_none()
            && (code == KeyCode::BackTab
                || (code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT)))
        {
            let mut policy = self.config.effective_permissions();
            policy.mode = if policy == PermissionPolicy::read_only_plan() {
                meh_core::PermissionMode::Ask
            } else {
                match policy.mode {
                    meh_core::PermissionMode::Ask => meh_core::PermissionMode::AutoApprove,
                    meh_core::PermissionMode::AutoApprove => meh_core::PermissionMode::FullAccess,
                    meh_core::PermissionMode::FullAccess => meh_core::PermissionMode::Ask,
                }
            };
            if policy == PermissionPolicy::read_only_plan() {
                policy = PermissionPolicy::from_mode(meh_core::PermissionMode::Ask);
            }
            let badge = policy.display_badge();
            self.config.set_permissions(policy);
            let _ = self.config.save_to_path(&self.config_path);
            self.dashboard
                .actions
                .push_back(DashboardAction::SetPermissionPolicy(self.runtime_policy()));
            self.notify(ToastNotification {
                title: "Permission mode".into(),
                body: badge,
            });
            return;
        }
        if modifiers.contains(KeyModifiers::ALT) && matches!(code, KeyCode::Up | KeyCode::Down) {
            let area = view::timeline_area(viewport, self);
            let view = TimelineView::new(
                &self.timeline,
                area.width,
                &self.palette(),
                &self.timeline_style(),
            );
            let max = view.max_offset(area.height);
            self.scroll_offset = if code == KeyCode::Up {
                self.scroll_offset.saturating_add(3).min(max)
            } else {
                self.scroll_offset.min(max).saturating_sub(3)
            };
            return;
        }
        let cursor = self.cursor();
        // Force-send (steer) while the agent is busy: interrupts active turn and sends immediately.
        if self.agent_busy && !self.input.trim().is_empty() && is_steer {
            self.steer_input();
            return;
        }
        // Configurable newline chord (default Alt+Enter, plus Shift+Enter / Ctrl+J / Ctrl+Enter).
        if is_newline {
            self.input.insert(cursor, '\n');
            self.input_cursor = cursor + 1;
            self.history_index = None;
            self.completion.close();
            return;
        }

        // Standard Readline / Emacs composer shortcuts.
        if modifiers.contains(KeyModifiers::CONTROL) {
            match code {
                KeyCode::Char('a' | 'A') => {
                    self.input_cursor = self.line_bounds(cursor).0;
                    return;
                }
                KeyCode::Char('e' | 'E') => {
                    self.input_cursor = self.line_bounds(cursor).1;
                    return;
                }
                KeyCode::Char('u' | 'U') => {
                    let start = self.line_bounds(cursor).0;
                    self.input.drain(start..cursor);
                    self.input_cursor = start;
                    self.refresh_completion();
                    return;
                }
                KeyCode::Char('k' | 'K') => {
                    let end = self.line_bounds(cursor).1;
                    self.input.drain(cursor..end);
                    self.input_cursor = cursor;
                    self.refresh_completion();
                    return;
                }
                KeyCode::Char('w' | 'W') => {
                    let before = &self.input[..cursor];
                    let trimmed = before.trim_end_matches(|c: char| c.is_whitespace() && c != '\n');
                    let start = trimmed.rfind(char::is_whitespace).map_or(0, |i| {
                        i + trimmed[i..].chars().next().map_or(1, char::len_utf8)
                    });
                    let start = start.min(cursor);
                    self.input.drain(start..cursor);
                    self.input_cursor = start;
                    self.refresh_completion();
                    return;
                }
                KeyCode::Char('v' | 'V') => {
                    self.paste_from_clipboard();
                    return;
                }
                KeyCode::Char('l' | 'L') => {
                    self.scroll_offset = 0;
                    return;
                }
                _ => {}
            }
        }

        let prev = || {
            self.input[..cursor]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
        };
        let next = || {
            self.input[cursor..]
                .graphemes(true)
                .next()
                .map_or(cursor, |ch| cursor + ch.len())
        };
        self.input_cursor = match code {
            KeyCode::Enter => {
                // Claude Code-style trailing `\` + Enter inserts a newline.
                if self.input[..cursor].ends_with('\\') {
                    self.input.replace_range(cursor - 1..cursor, "\n");
                    self.input_cursor = cursor;
                    self.completion.close();
                    return;
                }
                self.submit_input();
                return;
            }
            KeyCode::Up => {
                if !self.move_cursor_vertical(false) {
                    self.browse_history(true);
                }
                self.refresh_completion();
                return;
            }
            KeyCode::Down => {
                if !self.move_cursor_vertical(true) {
                    self.browse_history(false);
                }
                self.refresh_completion();
                return;
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let area = view::timeline_area(viewport, self);
                let view = TimelineView::new(
                    &self.timeline,
                    area.width,
                    &self.palette(),
                    &self.timeline_style(),
                );
                let max = view.max_offset(area.height);
                let page = usize::from(area.height.saturating_sub(1).max(1));
                self.scroll_offset = if code == KeyCode::PageUp {
                    self.scroll_offset.saturating_add(page).min(max)
                } else {
                    self.scroll_offset.min(max).saturating_sub(page)
                };
                return;
            }
            KeyCode::Esc => {
                if self.input.is_empty() && !self.queued_prompts.is_empty() {
                    self.input = self.queued_prompts.drain(..).collect::<Vec<_>>().join("\n");
                    self.input_cursor = self.input.len();
                } else if self.agent_busy {
                    self.interrupt_agent();
                } else {
                    self.dismiss_toast(Instant::now());
                }
                return;
            }
            KeyCode::Home => self.line_bounds(cursor).0,
            KeyCode::End => self.line_bounds(cursor).1,
            KeyCode::Left => prev(),
            KeyCode::Right => next(),
            KeyCode::Backspace => {
                let start = prev();
                self.input.drain(start..cursor);
                self.history_index = None;
                start
            }
            KeyCode::Delete => {
                self.input.drain(cursor..next());
                self.history_index = None;
                cursor
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                self.input.insert(cursor, c);
                self.history_index = None;
                cursor + c.len_utf8()
            }
            _ => return,
        };
        self.input_cursor = self.cursor();
        self.refresh_completion();
    }

    fn handle_theme_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        theme_modal::handle_key(self, code, modifiers);
    }
}

/// Launch the interactive ratatui terminal UI.
pub fn run_tui(config: AppConfig) -> io::Result<()> {
    run(config, None, None)
}

/// Launch the same shell with incoming timeline and recovery events from a session.
pub fn run_tui_with_events(config: AppConfig, events: Receiver<TuiEvent>) -> io::Result<()> {
    run(config, Some(events), None)
}

/// Launch with an event stream and an outbound channel for dashboard requests.
pub fn run_tui_with_dashboard(
    config: AppConfig,
    events: Receiver<TuiEvent>,
    actions: std::sync::mpsc::Sender<dashboard::DashboardAction>,
) -> io::Result<()> {
    run(config, Some(events), Some(actions))
}

struct TerminalSession {
    enhanced_keys: bool,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        if self.enhanced_keys {
            let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
        let _ = disable_raw_mode();
    }
}

fn run(
    config: AppConfig,
    events: Option<Receiver<TuiEvent>>,
    actions: Option<std::sync::mpsc::Sender<dashboard::DashboardAction>>,
) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
    let enhanced_keys = execute!(
        stdout,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )
    .is_ok();
    let _session = TerminalSession { enhanced_keys };
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
    let mut state = AppState::new(config);
    let mut dirty = true;

    while !state.should_quit {
        if let Some(actions) = &actions {
            while let Some(action) = state.dashboard.actions.pop_front() {
                if actions.send(action).is_err() {
                    state.dashboard.login_pending = false;
                    state.dashboard.login_error =
                        Some("The application connection has closed.".into());
                    state.notify(ToastNotification {
                        title: "Action unavailable".into(),
                        body: "The application connection has closed.".into(),
                    });
                    dirty = true;
                }
            }
        } else if !state.dashboard.actions.is_empty() {
            state.dashboard.actions.clear();
            state.dashboard.login_pending = false;
            state.dashboard.login_error =
                Some("This session has no dashboard service connected.".into());
            state.notify(ToastNotification {
                title: "Action unavailable".into(),
                body: "This session has no dashboard service connected.".into(),
            });
            dirty = true;
        }
        if let Some(events) = &events {
            for event in events.try_iter().take(128) {
                state.handle_event(event);
                dirty = true;
            }
        }
        dirty |= state.update_toasts(Instant::now());
        dirty |= state.refresh_git_branch(Instant::now());
        if state.agent_busy || state.has_active_background_tasks() {
            dirty = true;
        }
        if dirty {
            terminal.draw(|frame| draw_ui(frame, &state))?;
        }
        dirty = false;

        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key)
                    if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    let size = terminal.size()?;
                    state.handle_key(
                        key.code,
                        key.modifiers,
                        Rect::new(0, 0, size.width, size.height),
                    );
                    dirty = true;
                }
                Event::Paste(text) => {
                    state.handle_paste(&text);
                    dirty = true;
                }
                Event::Resize(_, _) => dirty = true,
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod connect_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod tasks_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod timeline_tests;
#[cfg(test)]
mod usage_tests;
