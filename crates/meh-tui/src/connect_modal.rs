//! `/connect` connector hub: public view contracts, modal state, key handling, slash
//! shortcuts and runtime events. Rendering lives in `connect_view`.
//!
//! Every change is two-step: a key opens a form or a confirmation, and only submitting it
//! emits a [`DashboardAction`]. The TUI itself never writes connector configuration.

use crate::dashboard::{ConnectSection, DashboardAction};
use crate::{ActiveModal, AppState, TimelineEntry};
use crossterm::event::KeyCode;
use meh_core::{
    mcp_connector, parse_remote_target, App, AppLink, McpConnectorCatalogEntry, RemoteAccessMode,
    RemoteHostConfig, MCP_CONNECTOR_CATALOG,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub(crate) const USAGE: &str = "/connect [list | mcp [list|add <preset>|remove <name>] | \
app [list|setup <app>|remove <app>|test] | agent [list|add|remove <id>] | \
remote [list|test <id>|remove <id>]]";

/// Target `mcp.json` for a connector change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectScope {
    #[default]
    Global,
    Project,
}

impl ConnectScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Project => "Project",
        }
    }
}

/// Outcome of an ACP handshake or remote connectivity test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectTestResult {
    pub ok: bool,
    pub message: String,
    pub elapsed_ms: Option<u64>,
}

/// A configured MCP server as shown by `/connect` (secrets already redacted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectMcpServer {
    pub name: String,
    pub scope: ConnectScope,
    pub transport: String,
    pub summary: String,
    pub connected: Option<bool>,
    pub tool_count: usize,
    pub preset_id: Option<String>,
}

/// An app that can use Meow Harness (Apps tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectApp {
    pub app: App,
    /// Settings file Meow Harness writes; `None` for apps set up in their own UI.
    pub settings_path: Option<String>,
    /// `meh` command currently registered in that file.
    pub configured_command: Option<String>,
    /// Settings fragment, or the values to type into the app.
    pub snippet: String,
}

impl ConnectApp {
    pub fn configured(&self) -> bool {
        self.configured_command.is_some()
    }
}

/// An external ACP agent registered as a provider (Agents tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectAgent {
    pub id: String,
    pub display_name: String,
    pub command: String,
    pub args: Vec<String>,
    pub enabled: bool,
}

/// Everything the connector hub displays, pushed by the runtime.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConnectSnapshot {
    pub mcp_servers: Vec<ConnectMcpServer>,
    pub runtimes: Vec<(String, bool)>,
    pub project_available: bool,
    /// The `meh` binary other apps are pointed at.
    pub binary_path: String,
    pub apps: Vec<ConnectApp>,
    pub agents: Vec<ConnectAgent>,
    pub remotes: Vec<RemoteHostConfig>,
}

/// Launch target of a custom MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectMcpTarget {
    Stdio { command: String, args: Vec<String> },
    Http { url: String },
}

/// Hub tabs: tools meh uses (MCP), apps that use meh, agents meh drives (ACP), and remotes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ConnectTab {
    #[default]
    Mcp,
    Apps,
    Agents,
    Remotes,
}

impl ConnectTab {
    pub const ALL: [Self; 4] = [Self::Mcp, Self::Apps, Self::Agents, Self::Remotes];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mcp => "Tools (MCP)",
            Self::Apps => "Apps",
            Self::Agents => "Agents (ACP)",
            Self::Remotes => "Remotes (VPS)",
        }
    }

    fn step(self, forward: bool) -> Self {
        let index = self as usize + if forward { 1 } else { Self::ALL.len() - 1 };
        Self::ALL[index % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormKind {
    McpCustom,
    Agent,
    Remote,
}

impl FormKind {
    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Self::McpCustom => &["name", "command or URL"],
            Self::Agent => &["id", "command args"],
            Self::Remote => &["id", "user@host", "port", "identity_file", "mode"],
        }
    }
}

/// Inline multi-field text form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConnectForm {
    pub kind: FormKind,
    pub fields: Vec<String>,
    pub active: usize,
    pub error: Option<String>,
}

impl ConnectForm {
    fn new(kind: FormKind) -> Self {
        let mut fields = vec![String::new(); kind.labels().len()];
        if kind == FormKind::Remote {
            fields[2] = RemoteHostConfig::new("", "", "").port.to_string();
            fields[4] = RemoteAccessMode::Ask.cli_name().into();
        }
        Self {
            kind,
            fields,
            active: 0,
            error: None,
        }
    }
}

/// Pending second step of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConnectConfirm {
    AddPreset {
        preset_id: &'static str,
        scope: ConnectScope,
        install: bool,
        /// `Some` while the custom HTTP bridge URL input is open.
        url: Option<String>,
        error: Option<String>,
    },
    RemoveMcp {
        name: String,
        scope: ConnectScope,
    },
    RemoveAgent {
        id: String,
    },
    /// Write (or with `remove`, delete) the Meow Harness entry in an app's settings file.
    SetupApp {
        app: App,
        settings_path: String,
        binary_path: String,
        remove: bool,
    },
    RemoveRemote {
        id: String,
    },
    /// Switching an existing remote to `Allow`.
    AllowMode {
        id: String,
        target: String,
    },
    /// Registering a new remote that starts in `Allow`; the form stays open underneath.
    AddAllowRemote(Box<RemoteHostConfig>),
}

/// View state of the connector hub. Test results and busy flags outlive the modal.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConnectModalState {
    pub tab: ConnectTab,
    pub selected: usize,
    pub scope: ConnectScope,
    pub detail_scroll: u16,
    pub form: Option<ConnectForm>,
    pub confirm: Option<ConnectConfirm>,
    /// In-modal status line: `(ok, message)`.
    pub notice: Option<(bool, String)>,
    /// Description of the last requested change that has not been acknowledged.
    pub pending: Option<String>,
    pub acp_testing: bool,
    pub acp_test: Option<ConnectTestResult>,
    pub remote_testing: BTreeSet<String>,
    pub remote_tests: BTreeMap<String, ConnectTestResult>,
    /// Whether the runtime has delivered at least one snapshot.
    pub loaded: bool,
    /// `/connect mcp remove <name>` issued before the first snapshot arrived.
    pub awaiting_remove: Option<String>,
    /// `/connect app setup|remove <app>` issued before the first snapshot arrived.
    pub awaiting_app: Option<(App, bool)>,
}

/// One row of the Tools (MCP) list.
pub(crate) enum McpRow<'a> {
    Preset {
        entry: &'static McpConnectorCatalogEntry,
        server: Option<&'a ConnectMcpServer>,
    },
    Custom(&'a ConnectMcpServer),
}

impl<'a> McpRow<'a> {
    pub fn server(&self) -> Option<&'a ConnectMcpServer> {
        match self {
            Self::Preset { server, .. } => *server,
            Self::Custom(server) => Some(server),
        }
    }
}

pub(crate) fn matches_preset(server: &ConnectMcpServer, entry: &McpConnectorCatalogEntry) -> bool {
    server.preset_id.as_deref() == Some(entry.id) || server.name == entry.id
}

/// Catalog presets followed by custom servers. A preset configured in both scopes shows
/// the entry of the currently selected `scope`.
pub(crate) fn mcp_rows(snapshot: &ConnectSnapshot, scope: ConnectScope) -> Vec<McpRow<'_>> {
    let presets = MCP_CONNECTOR_CATALOG.iter().map(|entry| {
        let mut matching = snapshot
            .mcp_servers
            .iter()
            .filter(|server| matches_preset(server, entry));
        let first = matching.clone().next();
        McpRow::Preset {
            entry,
            server: matching.find(|server| server.scope == scope).or(first),
        }
    });
    let custom = snapshot
        .mcp_servers
        .iter()
        .filter(|server| {
            !MCP_CONNECTOR_CATALOG
                .iter()
                .any(|entry| matches_preset(server, entry))
        })
        .map(McpRow::Custom);
    presets.chain(custom).collect()
}

pub(crate) fn row_count(app: &AppState) -> usize {
    match app.connect_ui.tab {
        ConnectTab::Mcp => mcp_rows(&app.connect, app.connect_ui.scope).len(),
        ConnectTab::Apps => app.connect.apps.len(),
        ConnectTab::Agents => app.connect.agents.len(),
        ConnectTab::Remotes => app.connect.remotes.len(),
    }
}

/// Launch command of a preset as it will be configured, for previews.
pub(crate) fn preset_command(app: &AppState, entry: &McpConnectorCatalogEntry) -> String {
    let root = app.working_directory.display().to_string();
    std::iter::once(entry.command.to_string())
        .chain(entry.args.iter().map(|arg| {
            let arg = arg.replace(meh_core::WORKSPACE_ROOT_PLACEHOLDER, &root);
            if arg.contains(char::is_whitespace) {
                format!("\"{arg}\"")
            } else {
                arg
            }
        }))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `mcp.json` a change in `scope` writes to.
pub(crate) fn target_file(app: &AppState, scope: ConnectScope) -> String {
    let path = match scope {
        ConnectScope::Global => app.config_path.parent().map(|dir| dir.join("mcp.json")),
        ConnectScope::Project => app
            .project_root
            .as_ref()
            .map(|root| root.join(".meh").join("mcp.json")),
    };
    path.unwrap_or_else(|| PathBuf::from(".meh/mcp.json"))
        .display()
        .to_string()
}

/// Open the hub on `tab` with a fresh view and ask the runtime for current data.
pub(crate) fn open(app: &mut AppState, tab: ConnectTab) {
    let ui = &mut app.connect_ui;
    ui.tab = tab;
    ui.selected = 0;
    ui.scope = ConnectScope::Global;
    ui.detail_scroll = 0;
    ui.form = None;
    ui.confirm = None;
    ui.notice = None;
    ui.awaiting_remove = None;
    ui.awaiting_app = None;
    app.modal = ActiveModal::Connect;
    app.dashboard
        .actions
        .push_back(DashboardAction::RefreshConnect);
}

fn note(app: &mut AppState, ok: bool, message: impl Into<String>) {
    app.connect_ui.notice = Some((ok, message.into()));
}

fn dispatch(app: &mut AppState, action: DashboardAction, pending: String) {
    app.connect_ui.notice = None;
    app.connect_ui.pending = Some(pending);
    app.dashboard.actions.push_back(action);
}

fn ask(app: &mut AppState, confirm: ConnectConfirm) {
    app.connect_ui.notice = None;
    app.connect_ui.confirm = Some(confirm);
}

fn open_form(app: &mut AppState, kind: FormKind) {
    app.connect_ui.notice = None;
    app.connect_ui.form = Some(ConnectForm::new(kind));
}

pub(crate) fn handle_key(app: &mut AppState, key: KeyCode) {
    if app.connect_ui.confirm.is_some() {
        handle_confirm_key(app, key);
    } else if app.connect_ui.form.is_some() {
        handle_form_key(app, key);
    } else {
        handle_browse_key(app, key);
    }
}

/// The focused text input, if any; focusing it for an edit clears its stale error.
pub(crate) fn text_field(app: &mut AppState) -> Option<&mut String> {
    match (&mut app.connect_ui.confirm, &mut app.connect_ui.form) {
        (
            Some(ConnectConfirm::AddPreset {
                url: Some(url),
                error,
                ..
            }),
            _,
        ) => {
            *error = None;
            Some(url)
        }
        (None, Some(form)) => {
            form.error = None;
            Some(&mut form.fields[form.active])
        }
        _ => None,
    }
}

fn handle_browse_key(app: &mut AppState, key: KeyCode) {
    let total = row_count(app);
    let tab = app.connect_ui.tab;
    match key {
        KeyCode::Esc => app.modal = ActiveModal::None,
        KeyCode::Left | KeyCode::BackTab | KeyCode::Right | KeyCode::Tab => {
            let ui = &mut app.connect_ui;
            ui.tab = ui.tab.step(matches!(key, KeyCode::Right | KeyCode::Tab));
            ui.selected = 0;
            ui.detail_scroll = 0;
            ui.notice = None;
        }
        KeyCode::Up | KeyCode::Down => {
            let ui = &mut app.connect_ui;
            ui.selected = if key == KeyCode::Up {
                ui.selected.saturating_sub(1)
            } else {
                (ui.selected + 1).min(total.saturating_sub(1))
            };
            ui.detail_scroll = 0;
        }
        KeyCode::PageUp => {
            app.connect_ui.detail_scroll = app.connect_ui.detail_scroll.saturating_sub(5)
        }
        KeyCode::PageDown => {
            app.connect_ui.detail_scroll = app.connect_ui.detail_scroll.saturating_add(5).min(200)
        }
        _ => match tab {
            ConnectTab::Mcp => handle_mcp_key(app, key),
            ConnectTab::Apps => handle_app_key(app, key),
            ConnectTab::Agents => handle_agent_key(app, key),
            ConnectTab::Remotes => handle_remote_key(app, key),
        },
    }
}

fn handle_mcp_key(app: &mut AppState, key: KeyCode) {
    let selected = app.connect_ui.selected;
    match key {
        KeyCode::Char('s') => {
            if app.connect_ui.scope == ConnectScope::Project {
                app.connect_ui.scope = ConnectScope::Global;
            } else if app.connect.project_available {
                app.connect_ui.scope = ConnectScope::Project;
            } else {
                note(app, false, "No project directory is available.");
            }
        }
        KeyCode::Char('n') => open_form(app, FormKind::McpCustom),
        KeyCode::Char('t') => dispatch(
            app,
            DashboardAction::ConnectReconnectMcp,
            "Reconnecting MCP servers…".into(),
        ),
        KeyCode::Enter => {
            // Custom rows only show their detail; presets are the only addable rows.
            if let Some(entry) = MCP_CONNECTOR_CATALOG.get(selected) {
                let scope = app.connect_ui.scope;
                ask(app, add_preset_confirm(entry, scope));
            }
        }
        KeyCode::Char('d') => {
            let rows = mcp_rows(&app.connect, app.connect_ui.scope);
            match rows.get(selected).and_then(McpRow::server) {
                Some(server) => {
                    let confirm = ConnectConfirm::RemoveMcp {
                        name: server.name.clone(),
                        scope: server.scope,
                    };
                    ask(app, confirm);
                }
                None => note(app, false, "Not configured; there is nothing to remove."),
            }
        }
        _ => {}
    }
}

fn add_preset_confirm(
    entry: &'static McpConnectorCatalogEntry,
    scope: ConnectScope,
) -> ConnectConfirm {
    ConnectConfirm::AddPreset {
        preset_id: entry.id,
        scope,
        install: false,
        url: None,
        error: None,
    }
}

fn start_acp_test(app: &mut AppState) -> bool {
    if app.connect_ui.acp_testing {
        return false;
    }
    app.connect_ui.acp_testing = true;
    app.connect_ui.notice = None;
    app.dashboard
        .actions
        .push_back(DashboardAction::TestAcpBridge);
    true
}

fn start_remote_test(app: &mut AppState, id: &str) -> bool {
    if !app.connect_ui.remote_testing.insert(id.to_string()) {
        return false;
    }
    app.connect_ui.notice = None;
    app.dashboard
        .actions
        .push_back(DashboardAction::TestRemote { id: id.into() });
    true
}

fn binary_path(app: &AppState) -> String {
    if app.connect.binary_path.is_empty() {
        "meh".into()
    } else {
        app.connect.binary_path.clone()
    }
}

/// Post an app's setup values to the timeline so they can be copied from the terminal.
fn post_app_setup(app: &mut AppState, target: App) {
    let Some(entry) = app.connect.apps.iter().find(|a| a.app == target) else {
        note(app, false, "App status is not loaded yet.");
        return;
    };
    let mut text = format!(
        "{} — {}\n{}",
        target.display_name(),
        target.link().label(),
        target.summary()
    );
    if let Some(steps) = target.manual_steps() {
        text.push_str(&format!("\n\n{steps}"));
    } else if let Some(path) = &entry.settings_path {
        text.push_str(&format!("\n\nSettings file: {path}"));
    }
    text.push_str(&format!("\n\n{}", entry.snippet));
    app.timeline.push(TimelineEntry::System(text));
    app.scroll_offset = 0;
    note(
        app,
        true,
        format!(
            "{} setup posted to the timeline (Esc to view).",
            target.display_name()
        ),
    );
}

/// Enter on an app: write its settings when Meow Harness can, otherwise show the steps.
fn set_up_app(app: &mut AppState, target: App, remove: bool) {
    let Some(entry) = app.connect.apps.iter().find(|a| a.app == target) else {
        note(app, false, "App status is not loaded yet.");
        return;
    };
    let configured = entry.configured();
    let Some(settings_path) = entry.settings_path.clone() else {
        if remove {
            note(
                app,
                false,
                format!(
                    "{} is configured in its own settings; remove Meow Harness there.",
                    target.display_name()
                ),
            );
        } else {
            post_app_setup(app, target);
        }
        return;
    };
    if remove && !configured {
        note(
            app,
            false,
            format!("{} is not set up yet.", target.display_name()),
        );
        return;
    }
    let binary_path = binary_path(app);
    ask(
        app,
        ConnectConfirm::SetupApp {
            app: target,
            settings_path,
            binary_path,
            remove,
        },
    );
}

fn selected_app(app: &AppState) -> Option<App> {
    app.connect
        .apps
        .get(app.connect_ui.selected)
        .map(|entry| entry.app)
}

fn handle_app_key(app: &mut AppState, key: KeyCode) {
    let Some(target) = selected_app(app) else {
        return;
    };
    match key {
        KeyCode::Enter => set_up_app(app, target, false),
        KeyCode::Char('d') => set_up_app(app, target, true),
        KeyCode::Char('c') => post_app_setup(app, target),
        KeyCode::Char('t') if target.link() == AppLink::Acp => {
            if !start_acp_test(app) {
                note(app, false, "The meh --acp test is already running.");
            }
        }
        KeyCode::Char('t') => note(
            app,
            false,
            format!(
                "{} does not use ACP; there is no handshake to test.",
                target.display_name()
            ),
        ),
        _ => {}
    }
}

fn handle_agent_key(app: &mut AppState, key: KeyCode) {
    match key {
        KeyCode::Char('n') => open_form(app, FormKind::Agent),
        KeyCode::Char('d') => match app.connect.agents.get(app.connect_ui.selected) {
            Some(agent) => {
                let id = agent.id.clone();
                ask(app, ConnectConfirm::RemoveAgent { id });
            }
            None => note(app, false, "No agent selected."),
        },
        _ => {}
    }
}

fn handle_remote_key(app: &mut AppState, key: KeyCode) {
    if key == KeyCode::Char('n') {
        open_form(app, FormKind::Remote);
        return;
    }
    let Some(remote) = app.connect.remotes.get(app.connect_ui.selected) else {
        return;
    };
    let (id, target, mode) = (
        remote.id.clone(),
        remote.display_target(),
        remote.access_mode,
    );
    match key {
        KeyCode::Char('t') => {
            if !start_remote_test(app, &id) {
                note(app, false, format!("A test of {id} is already running."));
            }
        }
        KeyCode::Char('m') => {
            let mode = mode.cycle_next();
            if mode == RemoteAccessMode::Allow {
                ask(app, ConnectConfirm::AllowMode { id, target });
            } else {
                let pending = format!("Setting {id} to {}…", mode.label());
                dispatch(
                    app,
                    DashboardAction::ConnectSetRemoteMode { id, mode },
                    pending,
                );
            }
        }
        KeyCode::Char('d') => ask(app, ConnectConfirm::RemoveRemote { id }),
        _ => {}
    }
}

/// Validate an optional HTTP bridge URL typed into the preset confirmation.
fn parse_http_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    match rest {
        Some(rest)
            if !rest.is_empty() && !rest.starts_with('/') && !url.contains(char::is_whitespace) =>
        {
            Ok(url.to_string())
        }
        _ => Err("Enter an http:// or https:// URL without spaces.".into()),
    }
}

fn handle_confirm_key(app: &mut AppState, key: KeyCode) {
    // While the URL input is open, letters are text rather than yes/no/toggle keys.
    if let Some(ConnectConfirm::AddPreset {
        url: url @ Some(_),
        error,
        ..
    }) = &mut app.connect_ui.confirm
    {
        match key {
            KeyCode::Esc => {
                *url = None;
                *error = None;
                return;
            }
            KeyCode::Backspace => {
                if let Some(text) = url {
                    text.pop();
                }
                *error = None;
                return;
            }
            KeyCode::Char('u') if url.as_deref() == Some("") => {
                *url = None;
                *error = None;
                return;
            }
            KeyCode::Char(c) if !c.is_control() => {
                if let Some(text) = url {
                    text.push(c);
                }
                *error = None;
                return;
            }
            KeyCode::Enter => {}
            _ => return,
        }
    }

    match key {
        KeyCode::Esc | KeyCode::Char('n') => app.connect_ui.confirm = None,
        KeyCode::Enter | KeyCode::Char('y') => accept_confirm(app),
        KeyCode::Char('i') => {
            if let Some(ConnectConfirm::AddPreset {
                preset_id, install, ..
            }) = &mut app.connect_ui.confirm
            {
                if mcp_connector(preset_id).is_some_and(|e| e.optional_install_cmd.is_some()) {
                    *install = !*install;
                }
            }
        }
        KeyCode::Char('u') => {
            if let Some(ConnectConfirm::AddPreset { preset_id, url, .. }) =
                &mut app.connect_ui.confirm
            {
                if mcp_connector(preset_id).is_some_and(|e| e.supports_custom_url) {
                    *url = Some(String::new());
                }
            }
        }
        _ => {}
    }
}

fn accept_confirm(app: &mut AppState) {
    let Some(confirm) = app.connect_ui.confirm.take() else {
        return;
    };
    match confirm {
        ConnectConfirm::AddPreset {
            preset_id,
            scope,
            install,
            url,
            error: _,
        } => {
            let url = match url.as_deref().map(parse_http_url) {
                None => None,
                Some(Ok(url)) => Some(url),
                Some(Err(error)) => {
                    app.connect_ui.confirm = Some(ConnectConfirm::AddPreset {
                        preset_id,
                        scope,
                        install,
                        url,
                        error: Some(error),
                    });
                    return;
                }
            };
            dispatch(
                app,
                DashboardAction::ConnectAddMcpPreset {
                    preset_id: preset_id.into(),
                    scope,
                    install,
                    url,
                },
                format!("Adding {preset_id}…"),
            );
        }
        ConnectConfirm::RemoveMcp { name, scope } => {
            let pending = format!("Removing MCP server {name}…");
            dispatch(
                app,
                DashboardAction::ConnectRemoveMcp { name, scope },
                pending,
            );
        }
        ConnectConfirm::RemoveAgent { id } => {
            let pending = format!("Removing ACP agent {id}…");
            dispatch(app, DashboardAction::ConnectRemoveAcpAgent { id }, pending);
        }
        ConnectConfirm::SetupApp {
            app: target,
            remove,
            ..
        } => {
            let name = target.display_name();
            let pending = if remove {
                format!("Removing Meow Harness from {name}…")
            } else {
                format!("Setting up {name}…")
            };
            dispatch(
                app,
                DashboardAction::ConnectSetupApp {
                    app: target,
                    remove,
                },
                pending,
            );
        }
        ConnectConfirm::RemoveRemote { id } => {
            let pending = format!("Removing remote {id}…");
            dispatch(app, DashboardAction::ConnectRemoveRemote { id }, pending);
        }
        ConnectConfirm::AllowMode { id, .. } => {
            let pending = format!("Setting {id} to Allow…");
            dispatch(
                app,
                DashboardAction::ConnectSetRemoteMode {
                    id,
                    mode: RemoteAccessMode::Allow,
                },
                pending,
            );
        }
        ConnectConfirm::AddAllowRemote(remote) => {
            app.connect_ui.form = None;
            let pending = format!("Adding remote {}…", remote.id);
            dispatch(app, DashboardAction::ConnectAddRemote(*remote), pending);
        }
    }
}

fn handle_form_key(app: &mut AppState, key: KeyCode) {
    let Some(form) = &mut app.connect_ui.form else {
        return;
    };
    let count = form.fields.len();
    match key {
        KeyCode::Esc => app.connect_ui.form = None,
        KeyCode::Tab | KeyCode::Down => form.active = (form.active + 1) % count,
        KeyCode::BackTab | KeyCode::Up => form.active = (form.active + count - 1) % count,
        KeyCode::Backspace => {
            form.fields[form.active].pop();
            form.error = None;
        }
        KeyCode::Char(c) if !c.is_control() => {
            form.fields[form.active].push(c);
            form.error = None;
        }
        KeyCode::Enter => submit_form(app),
        _ => {}
    }
}

fn submit_form(app: &mut AppState) {
    let Some(form) = app.connect_ui.form.clone() else {
        return;
    };
    let result = match form.kind {
        FormKind::McpCustom => custom_mcp_action(app, &form.fields),
        FormKind::Agent => agent_action(app, &form.fields),
        FormKind::Remote => match remote_from_fields(app, &form.fields) {
            Ok(remote) if remote.access_mode == RemoteAccessMode::Allow => {
                ask(app, ConnectConfirm::AddAllowRemote(Box::new(remote)));
                return;
            }
            Ok(remote) => {
                let pending = format!("Adding remote {}…", remote.id);
                Ok((DashboardAction::ConnectAddRemote(remote), pending))
            }
            Err(error) => Err(error),
        },
    };
    match result {
        Ok((action, pending)) => {
            app.connect_ui.form = None;
            dispatch(app, action, pending);
        }
        Err(error) => {
            if let Some(form) = &mut app.connect_ui.form {
                form.error = Some(error);
            }
        }
    }
}

type FormResult = Result<(DashboardAction, String), String>;

fn custom_mcp_action(app: &AppState, fields: &[String]) -> FormResult {
    let name = fields[0].trim();
    let target = fields[1].trim();
    let name_ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !name_ok {
        return Err("Name: 1-64 of A-Z a-z 0-9 _ . - and not starting with - or .".into());
    }
    let scope = app.connect_ui.scope;
    if app
        .connect
        .mcp_servers
        .iter()
        .any(|server| server.name == name && server.scope == scope)
    {
        return Err(format!(
            "'{name}' already exists in {} scope; remove it first.",
            scope.label()
        ));
    }
    let target = if target.starts_with("http://") || target.starts_with("https://") {
        ConnectMcpTarget::Http {
            url: parse_http_url(target)?,
        }
    } else {
        let mut words = target.split_whitespace().map(String::from);
        let command = words.next().ok_or("Enter a command or an http(s) URL.")?;
        ConnectMcpTarget::Stdio {
            command,
            args: words.collect(),
        }
    };
    Ok((
        DashboardAction::ConnectAddMcpCustom {
            name: name.into(),
            scope,
            target,
        },
        format!("Adding {name}…"),
    ))
}

fn agent_action(app: &AppState, fields: &[String]) -> FormResult {
    let id = fields[0].trim();
    let id_ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !id_ok {
        return Err("Id: 1-64 of A-Z a-z 0-9 _ - and not starting with -".into());
    }
    if app.connect.agents.iter().any(|agent| agent.id == id) {
        return Err(format!("Agent '{id}' already exists; remove it first."));
    }
    let mut words = fields[1].split_whitespace().map(String::from);
    let command = words.next().ok_or("Enter the agent command.")?;
    Ok((
        DashboardAction::ConnectAddAcpAgent {
            id: id.into(),
            command,
            args: words.collect(),
        },
        format!("Adding ACP agent {id}…"),
    ))
}

fn remote_from_fields(app: &AppState, fields: &[String]) -> Result<RemoteHostConfig, String> {
    let [id, target, port, identity, mode] = fields else {
        return Err("Incomplete form.".into());
    };
    let id = id.trim();
    meh_core::validate_remote_id(id).map_err(|e| e.to_string())?;
    if app.connect.remotes.iter().any(|remote| remote.id == id) {
        return Err(format!("Remote '{id}' already exists; remove it first."));
    }
    let (user, host) = parse_remote_target(target.trim()).map_err(|e| e.to_string())?;
    let mut remote = RemoteHostConfig::new(id, user, host);
    let port = port.trim();
    if !port.is_empty() {
        remote.port = port
            .parse()
            .map_err(|_| "Port must be a number from 1 to 65535.".to_string())?;
    }
    let identity = identity.trim();
    if !identity.is_empty() {
        remote.identity_file = Some(PathBuf::from(identity));
    }
    let mode = mode.trim();
    if !mode.is_empty() {
        remote.access_mode = RemoteAccessMode::parse(mode)
            .ok_or_else(|| "Mode must be ask, read-only, or allow.".to_string())?;
    }
    remote.validate().map_err(|e| e.to_string())?;
    Ok(remote)
}

/// Move the selection to the MCP row for `name` and open its removal confirmation.
fn confirm_mcp_removal(app: &mut AppState, name: &str) -> bool {
    let scope = app.connect_ui.scope;
    let mut named = app.connect.mcp_servers.iter().filter(|s| s.name == name);
    let first = named.clone().next();
    let Some(server) = named.find(|s| s.scope == scope).or(first) else {
        return false;
    };
    let confirm = ConnectConfirm::RemoveMcp {
        name: server.name.clone(),
        scope: server.scope,
    };
    let row = mcp_rows(&app.connect, scope)
        .iter()
        .position(|row| match row {
            McpRow::Preset { entry, .. } => matches_preset(server, entry),
            McpRow::Custom(custom) => custom.name == name,
        });
    app.connect_ui.selected = row.unwrap_or(0);
    ask(app, confirm);
    true
}

/// `/connect …` shortcuts. Changes only ever open a confirmation; they are never applied
/// straight from the command line.
pub(crate) fn run_slash(app: &mut AppState, raw: &str, args: &str) {
    let words: Vec<&str> = args.split_whitespace().collect();
    let show = |app: &mut AppState, section| {
        app.queue_action(raw, DashboardAction::ShowConnect { section });
    };
    match words.as_slice() {
        [] => open(app, ConnectTab::Mcp),
        ["list"] => show(app, ConnectSection::All),
        ["mcp"] | ["mcp", "list"] => show(app, ConnectSection::Mcp),
        ["mcp", "add", preset] => {
            let Some(entry) = mcp_connector(preset) else {
                let known: Vec<_> = MCP_CONNECTOR_CATALOG.iter().map(|e| e.id).collect();
                app.timeline.push(TimelineEntry::Error(format!(
                    "Unknown MCP preset '{preset}'. Available: {}",
                    known.join(", ")
                )));
                return;
            };
            open(app, ConnectTab::Mcp);
            app.connect_ui.selected = MCP_CONNECTOR_CATALOG
                .iter()
                .position(|e| e.id == entry.id)
                .unwrap_or(0);
            ask(app, add_preset_confirm(entry, ConnectScope::Global));
        }
        ["mcp", "remove", name] => {
            open(app, ConnectTab::Mcp);
            if !confirm_mcp_removal(app, name) {
                if app.connect_ui.loaded {
                    note(app, false, format!("No configured MCP server '{name}'."));
                } else {
                    app.connect_ui.awaiting_remove = Some((*name).into());
                    note(
                        app,
                        false,
                        format!("'{name}' is not loaded yet; waiting for the server list…"),
                    );
                }
            }
        }
        ["app" | "apps"] | ["app" | "apps", "list"] => show(app, ConnectSection::Apps),
        ["app" | "apps", verb @ ("setup" | "remove"), name] => {
            let Some(target) = App::parse(name) else {
                let known: Vec<_> = App::ALL.iter().map(|a| a.id()).collect();
                app.timeline.push(TimelineEntry::Error(format!(
                    "Unknown app '{name}'. Available: {}",
                    known.join(", ")
                )));
                return;
            };
            open(app, ConnectTab::Apps);
            app.connect_ui.selected = App::ALL.iter().position(|a| *a == target).unwrap_or(0);
            if app.connect_ui.loaded {
                set_up_app(app, target, *verb == "remove");
            } else {
                app.connect_ui.awaiting_app = Some((target, *verb == "remove"));
                note(app, false, "Loading app status…");
            }
        }
        ["agent" | "agents"] | ["agent" | "agents", "list"] => show(app, ConnectSection::Agents),
        ["agent" | "agents", "add"] => {
            open(app, ConnectTab::Agents);
            open_form(app, FormKind::Agent);
        }
        ["agent" | "agents", "remove", id] => {
            open(app, ConnectTab::Agents);
            let row = app.connect.agents.iter().position(|a| a.id == *id);
            let known = row.is_some()
                || app
                    .config
                    .providers
                    .iter()
                    .any(|p| p.id == *id && p.kind == meh_core::ProviderKind::AcpAgent);
            if known {
                app.connect_ui.selected = row.unwrap_or(0);
                ask(app, ConnectConfirm::RemoveAgent { id: (*id).into() });
            } else {
                note(app, false, format!("No ACP agent '{id}'."));
            }
        }
        ["app" | "apps", "test"] => {
            app.timeline.push(TimelineEntry::User(raw.to_string()));
            let message = if start_acp_test(app) {
                "Testing the meh --acp handshake…"
            } else {
                "The meh --acp test is already running."
            };
            app.timeline.push(TimelineEntry::System(message.into()));
        }
        ["remote"] | ["remote", "list"] => show(app, ConnectSection::Remotes),
        ["remote", "test", id] => {
            app.timeline.push(TimelineEntry::User(raw.to_string()));
            let message = if start_remote_test(app, id) {
                format!("Testing remote {id}…")
            } else {
                format!("A test of {id} is already running.")
            };
            app.timeline.push(TimelineEntry::System(message));
        }
        ["remote", "remove", id] => {
            open(app, ConnectTab::Remotes);
            let row = app.connect.remotes.iter().position(|r| r.id == *id);
            if row.is_some() || app.config.remotes.iter().any(|r| r.id == *id) {
                app.connect_ui.selected = row.unwrap_or(0);
                ask(app, ConnectConfirm::RemoveRemote { id: (*id).into() });
            } else {
                note(app, false, format!("No configured remote '{id}'."));
            }
        }
        _ => app
            .timeline
            .push(TimelineEntry::Error(format!("Usage: {USAGE}"))),
    }
}

/// Replace the displayed data, keeping selection and state consistent with it.
pub(crate) fn on_snapshot(app: &mut AppState, snapshot: ConnectSnapshot) {
    app.connect = snapshot;
    app.connect_ui.loaded = true;
    if !app.connect.project_available {
        app.connect_ui.scope = ConnectScope::Global;
    }
    let remotes = &app.connect.remotes;
    app.connect_ui
        .remote_tests
        .retain(|id, _| remotes.iter().any(|remote| &remote.id == id));
    app.connect_ui.selected = app
        .connect_ui
        .selected
        .min(row_count(app).saturating_sub(1));
    if let Some((target, remove)) = app.connect_ui.awaiting_app.take() {
        let idle = app.modal == ActiveModal::Connect
            && app.connect_ui.tab == ConnectTab::Apps
            && app.connect_ui.form.is_none()
            && app.connect_ui.confirm.is_none();
        if idle {
            app.connect_ui.notice = None;
            set_up_app(app, target, remove);
        }
    }
    if let Some(name) = app.connect_ui.awaiting_remove.take() {
        let idle = app.modal == ActiveModal::Connect
            && app.connect_ui.tab == ConnectTab::Mcp
            && app.connect_ui.form.is_none()
            && app.connect_ui.confirm.is_none();
        if idle && !confirm_mcp_removal(app, &name) {
            note(app, false, format!("No configured MCP server '{name}'."));
        }
    }
}

/// Test results are shown inside the hub; when it is closed they go to the timeline.
fn report_test(app: &mut AppState, subject: &str, result: &ConnectTestResult) {
    if app.modal == ActiveModal::Connect {
        return;
    }
    let text = format!("{subject}: {}", describe_result(result));
    app.timeline.push(if result.ok {
        TimelineEntry::System(text)
    } else {
        TimelineEntry::Error(text)
    });
}

pub(crate) fn describe_result(result: &ConnectTestResult) -> String {
    let mark = if result.ok { "✓" } else { "✗" };
    match result.elapsed_ms {
        Some(ms) => format!("{mark} {} ({ms} ms)", result.message),
        None => format!("{mark} {}", result.message),
    }
}

pub(crate) fn on_acp_result(app: &mut AppState, result: ConnectTestResult) {
    app.connect_ui.acp_testing = false;
    report_test(app, "ACP handshake", &result);
    app.connect_ui.acp_test = Some(result);
}

pub(crate) fn on_remote_result(app: &mut AppState, id: String, result: ConnectTestResult) {
    app.connect_ui.remote_testing.remove(&id);
    report_test(app, &format!("Remote {id}"), &result);
    app.connect_ui.remote_tests.insert(id, result);
}

pub(crate) fn on_notice(app: &mut AppState, ok: bool, message: String) {
    app.timeline.push(if ok {
        TimelineEntry::System(message.clone())
    } else {
        TimelineEntry::Error(message.clone())
    });
    app.connect_ui.pending = None;
    app.connect_ui.notice = Some((ok, message));
}
