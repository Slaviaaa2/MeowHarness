//! View state and requests for provider, usage and history overlays.
use crate::{ActiveModal, AppState};
use crossterm::event::KeyCode;
use meh_core::{
    HistorySummary, ModelInfo, ProviderStatus, ResetEvent, ResetEventKind, StartupProviderState,
    UsageSnapshot,
};
use std::collections::{HashMap, VecDeque};
use zeroize::Zeroize;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DashboardAction {
    /// Clear the runtime conversation history for this session.
    ClearConversation,
    /// Normalized mode: "ask" | "auto_edit" | "plan" | "full_auto".
    SetPermissionMode(String),
    ShowSkills {
        reload: bool,
    },
    ShowContext,
    CompactConversation,
    ShowMcp,
    ShowAcp,
    ShowAgents,
    RunSubagent {
        provider_id: String,
        model_id: Option<String>,
        prompt: String,
    },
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
    Complete {
        provider_id: String,
        model_id: String,
        prompt: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub same_project: bool,
    pub is_current: bool,
}

/// Fresh snapshots from the application. No data is invented by the view.
#[derive(Debug, Clone, Default)]
pub struct DashboardData {
    pub statuses: HashMap<String, ProviderStatus>,
    pub startup: HashMap<String, StartupProviderState>,
    pub models: HashMap<String, Vec<ModelInfo>>,
    pub usage: Vec<UsageSnapshot>,
    pub reset_events: Vec<ResetEvent>,
    pub history: HistorySummary,
    pub history_models: Vec<meh_storage::ModelStats>,
    pub history_daily: Vec<meh_storage::DailyUsagePoint>,
}

#[derive(Default)]
pub struct DashboardState {
    pub statuses: HashMap<String, ProviderStatus>,
    pub startup: HashMap<String, StartupProviderState>,
    pub models: HashMap<String, Vec<ModelInfo>>,
    pub usage: Vec<UsageSnapshot>,
    pub reset_events: Vec<ResetEvent>,
    pub history: HistorySummary,
    pub history_models: Vec<meh_storage::ModelStats>,
    pub history_daily: Vec<meh_storage::DailyUsagePoint>,
    pub actions: VecDeque<DashboardAction>,
    pub selected_provider: usize,
    pub selected_model: usize,
    pub selected_session: usize,
    pub history_scroll: u16,
    pub usage_tab: usize,
    pub log_filter: usize,
    pub selected_ticket: usize,
    pub confirm_ticket: bool,
    pub login_template: usize,
    pub login_form: Option<LoginSubmission>,
    pub login_field: usize,
    pub login_error: Option<String>,
    pub login_pending: bool,
    pub sessions: Vec<SessionInfo>,
    pub selected_remote_session: usize,
    pub session_message: Option<String>,
}

impl DashboardState {
    pub fn update(&mut self, data: DashboardData) {
        self.statuses = data.statuses;
        self.startup = data.startup;
        self.models = data.models;
        self.usage = data.usage;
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
pub const TEMPLATES: [&str; 9] = [
    "OpenAI compatible",
    "Anthropic compatible",
    "Claude CLI/SDK",
    "ChatGPT OAuth",
    "Codex CLI",
    "Grok",
    "Gemini",
    "ACP",
    "Custom CLI",
];

pub(crate) fn handle_key(app: &mut AppState, key: KeyCode) {
    let d = &mut app.dashboard;
    if key == KeyCode::Esc {
        if app.modal == ActiveModal::Sessions && d.session_message.is_some() {
            d.session_message = None;
            return;
        }
        if app.modal == ActiveModal::Login && d.login_pending {
            return;
        }
        if d.confirm_ticket {
            d.confirm_ticket = false;
        } else if app.modal == ActiveModal::Login && d.login_form.is_some() && !d.login_pending {
            d.login_form = None;
            d.login_error = None;
        } else {
            app.modal = ActiveModal::None;
        }
        return;
    }
    match app.modal {
        ActiveModal::Providers => {
            let count = app.config.providers.len();
            match key {
                KeyCode::Up | KeyCode::Char('k') => {
                    d.selected_provider = d.selected_provider.saturating_sub(1);
                    d.selected_model = 0;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    d.selected_provider = (d.selected_provider + 1).min(count.saturating_sub(1));
                    d.selected_model = 0;
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    d.selected_model = d.selected_model.saturating_sub(1)
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(p) = app.config.providers.get(d.selected_provider) {
                        let n = d.models.get(&p.id).map_or(0, Vec::len);
                        d.selected_model = (d.selected_model + 1).min(n.saturating_sub(1));
                    }
                }
                KeyCode::Enter => {
                    if let Some(p) = app.config.providers.get_mut(d.selected_provider) {
                        if p.enabled {
                            app.config.general.default_provider = Some(p.id.clone());
                            if let Some(m) =
                                d.models.get(&p.id).and_then(|m| m.get(d.selected_model))
                            {
                                p.default_model = Some(m.id.clone());
                            }
                            app.modal = ActiveModal::None;
                        }
                    }
                }
                _ => {}
            }
        }
        ActiveModal::Usage => {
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
                KeyCode::Left | KeyCode::Right | KeyCode::Tab => d.usage_tab = 1 - d.usage_tab,
                KeyCode::Char('R') => d.actions.push_back(DashboardAction::RefreshUsage),
                KeyCode::Char('r') if d.usage_tab == 0 && !eligible_tickets(d).is_empty() => {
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
        ActiveModal::History => match key {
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
                d.selected_session =
                    (d.selected_session + 1).min(d.history.recent_sessions.len().saturating_sub(1))
            }
            KeyCode::Enter => {
                if let Some(session) = d.history.recent_sessions.get(d.selected_session) {
                    d.actions
                        .push_back(DashboardAction::InspectSession(session.id.clone()));
                }
            }
            _ => {}
        },
        ActiveModal::Sessions => {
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
        ActiveModal::Login if d.login_form.is_some() => {
            if d.login_pending {
                return;
            }
            let form = d.login_form.as_mut().expect("form exists");
            match key {
                KeyCode::Up => d.login_field = d.login_field.saturating_sub(1),
                KeyCode::Down | KeyCode::Tab => {
                    d.login_field =
                        (d.login_field + 1).min(if matches!(form.template, 0 | 1 | 5 | 6) {
                            3
                        } else {
                            2
                        })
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
                        d.actions
                            .push_back(DashboardAction::RegisterProvider(form.clone()));
                        form.secret.zeroize();
                    }
                }
                _ => {}
            }
        }
        ActiveModal::Login => match key {
            KeyCode::Up | KeyCode::Char('k') => {
                d.login_template = d.login_template.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                d.login_template = (d.login_template + 1).min(TEMPLATES.len() - 1)
            }
            KeyCode::Enter => {
                if matches!(d.login_template, 0 | 1 | 2 | 4 | 5 | 6 | 7 | 8) {
                    d.login_field = 0;
                    d.login_error = None;
                    let mut form = LoginSubmission::default();
                    form.template = d.login_template;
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
        },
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
