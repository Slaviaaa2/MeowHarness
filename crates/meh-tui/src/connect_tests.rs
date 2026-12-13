use super::*;
use crate::connect_modal::{ConnectConfirm, ConnectTab};
use crate::dashboard::{ConnectSection, DashboardAction};
use meh_core::{RemoteAccessMode, RemoteHostConfig};
use ratatui::backend::TestBackend;

const VIEWPORT: Rect = Rect::new(0, 0, 140, 40);

/// App rooted in a tempdir, so no test can reach the real `~/.meh`.
fn isolated_app(dir: &std::path::Path) -> AppState {
    let mut state = AppState::new(AppConfig::default());
    state.config_path = dir.join("config.toml");
    state.working_directory = dir.to_path_buf();
    state.light_terminal = false;
    state
}

fn server(name: &str, scope: ConnectScope, preset: Option<&str>) -> ConnectMcpServer {
    ConnectMcpServer {
        name: name.into(),
        scope,
        transport: "stdio".into(),
        summary: format!("{name} summary"),
        connected: Some(true),
        tool_count: 3,
        preset_id: preset.map(Into::into),
    }
}

fn snapshot() -> ConnectSnapshot {
    ConnectSnapshot {
        mcp_servers: vec![
            server("godot", ConnectScope::Project, Some("godot")),
            server("my-server", ConnectScope::Global, None),
        ],
        runtimes: vec![("npx".into(), true), ("uvx".into(), false)],
        project_available: true,
        binary_path: "/opt/meh".into(),
        apps: meh_core::App::ALL
            .iter()
            .map(|&app| {
                let settings_path = match app {
                    meh_core::App::Orca | meh_core::App::OtherAcp => None,
                    _ => Some(format!("/tmp/{}/settings.json", app.id())),
                };
                ConnectApp {
                    app,
                    settings_path,
                    configured_command: (app == meh_core::App::Zed).then(|| "/opt/meh".into()),
                    snippet: format!("{{\"{}\": true}}", app.id()),
                }
            })
            .collect(),
        agents: vec![ConnectAgent {
            id: "gemini".into(),
            display_name: "Gemini ACP".into(),
            command: "gemini".into(),
            args: vec!["--acp".into()],
            enabled: true,
        }],
        remotes: vec![
            RemoteHostConfig::new("prod", "deploy", "example.com"),
            RemoteHostConfig::new("lab", "ops", "10.0.0.5"),
        ],
    }
}

fn key(state: &mut AppState, code: KeyCode) {
    state.handle_key(code, KeyModifiers::NONE, VIEWPORT);
}

fn type_text(state: &mut AppState, text: &str) {
    for ch in text.chars() {
        key(state, KeyCode::Char(ch));
    }
}

fn run_command(state: &mut AppState, line: &str) {
    type_text(state, line);
    key(state, KeyCode::Esc);
    key(state, KeyCode::Enter);
}

fn actions(state: &mut AppState) -> Vec<DashboardAction> {
    state.dashboard.actions.drain(..).collect()
}

/// Opened hub with a loaded snapshot and no queued actions.
fn hub(dir: &std::path::Path) -> AppState {
    let mut state = isolated_app(dir);
    run_command(&mut state, "/connect");
    state.handle_event(TuiEvent::ConnectUpdated(Box::new(snapshot())));
    actions(&mut state);
    state
}

fn go_to(state: &mut AppState, tab: ConnectTab, row: usize) {
    while state.connect_ui.tab != tab {
        key(state, KeyCode::Right);
    }
    for _ in 0..40 {
        key(state, KeyCode::Up);
    }
    for _ in 0..row {
        key(state, KeyCode::Down);
    }
}

fn preset_row(id: &str) -> usize {
    meh_core::MCP_CONNECTOR_CATALOG
        .iter()
        .position(|e| e.id == id)
        .unwrap()
}

fn render(state: &AppState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, state)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn last_entry(state: &AppState) -> &TimelineEntry {
    state.timeline.last().expect("timeline entry")
}

#[test]
fn command_and_aliases_open_the_hub_and_refresh() {
    let dir = tempfile::tempdir().unwrap();
    for command in ["/connect", "/conn", "/integrations"] {
        let mut state = isolated_app(dir.path());
        run_command(&mut state, command);
        assert_eq!(state.modal, ActiveModal::Connect, "{command}");
        assert_eq!(actions(&mut state), [DashboardAction::RefreshConnect]);
        key(&mut state, KeyCode::Esc);
        assert_eq!(state.modal, ActiveModal::None);
    }
    assert!(commands::BUILTIN_COMMANDS
        .iter()
        .any(|c| c.name == "/connect"));
}

#[test]
fn tabs_switch_and_are_blocked_by_form_and_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    key(&mut state, KeyCode::Right);
    assert_eq!(state.connect_ui.tab, ConnectTab::Apps);
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.connect_ui.tab, ConnectTab::Agents);
    key(&mut state, KeyCode::Right);
    assert_eq!(state.connect_ui.tab, ConnectTab::Remotes);
    key(&mut state, KeyCode::Right);
    assert_eq!(state.connect_ui.tab, ConnectTab::Mcp);
    key(&mut state, KeyCode::Left);
    assert_eq!(state.connect_ui.tab, ConnectTab::Remotes);
    key(&mut state, KeyCode::BackTab);
    assert_eq!(state.connect_ui.tab, ConnectTab::Agents);

    go_to(&mut state, ConnectTab::Mcp, 0);
    key(&mut state, KeyCode::Char('n'));
    for code in [
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Tab,
        KeyCode::BackTab,
    ] {
        key(&mut state, code);
        assert_eq!(state.connect_ui.tab, ConnectTab::Mcp);
    }
    key(&mut state, KeyCode::Esc);
    assert!(state.connect_ui.form.is_none());
    assert_eq!(state.modal, ActiveModal::Connect);

    key(&mut state, KeyCode::Enter);
    for code in [
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Tab,
        KeyCode::BackTab,
    ] {
        key(&mut state, code);
        assert_eq!(state.connect_ui.tab, ConnectTab::Mcp);
    }
    key(&mut state, KeyCode::Esc);
    assert!(state.connect_ui.confirm.is_none());
    assert_eq!(state.modal, ActiveModal::Connect);
    key(&mut state, KeyCode::Esc);
    assert_eq!(state.modal, ActiveModal::None);
    assert!(actions(&mut state).is_empty());
}

#[test]
fn selection_clamps_on_keys_and_on_smaller_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    for _ in 0..40 {
        key(&mut state, KeyCode::Down);
    }
    // Eight presets plus the one custom server.
    assert_eq!(state.connect_ui.selected, 8);
    state.handle_event(TuiEvent::ConnectUpdated(Box::default()));
    assert_eq!(state.connect_ui.selected, 7);
    go_to(&mut state, ConnectTab::Remotes, 5);
    assert_eq!(state.connect_ui.selected, 0);
    key(&mut state, KeyCode::Up);
    assert_eq!(state.connect_ui.selected, 0);
    // Keys on an empty remote list do nothing.
    for ch in ['m', 't', 'd'] {
        key(&mut state, KeyCode::Char(ch));
    }
    assert!(state.connect_ui.confirm.is_none());
    assert!(actions(&mut state).is_empty());
}

#[test]
fn preset_add_needs_a_second_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Mcp, preset_row("playwright"));
    key(&mut state, KeyCode::Enter);
    assert!(actions(&mut state).is_empty());
    let screen = render(&state, 140, 40);
    assert!(screen.contains("npx -y @playwright/mcp@latest"), "{screen}");
    assert!(
        screen.contains("npx -y playwright install chromium"),
        "{screen}"
    );
    assert!(screen.contains("mcp.json"), "{screen}");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddMcpPreset {
            preset_id: "playwright".into(),
            scope: ConnectScope::Global,
            install: false,
            url: None,
        }]
    );
    assert!(state.connect_ui.confirm.is_none());
    assert!(state.connect_ui.pending.is_some());

    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Char('i'));
    key(&mut state, KeyCode::Char('y'));
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddMcpPreset {
            preset_id: "playwright".into(),
            scope: ConnectScope::Global,
            install: true,
            url: None,
        }]
    );

    for cancel in [KeyCode::Esc, KeyCode::Char('n')] {
        key(&mut state, KeyCode::Enter);
        key(&mut state, cancel);
        assert!(state.connect_ui.confirm.is_none());
        assert_eq!(state.modal, ActiveModal::Connect);
        assert!(actions(&mut state).is_empty());
    }
}

#[test]
fn unity_accepts_a_custom_bridge_url() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Mcp, preset_row("unity"));
    key(&mut state, KeyCode::Enter);
    // Unity has no install step, so `i` is inert.
    key(&mut state, KeyCode::Char('i'));
    key(&mut state, KeyCode::Char('u'));
    key(&mut state, KeyCode::Enter);
    assert!(actions(&mut state).is_empty(), "empty URL must not submit");
    type_text(&mut state, "http://localhost:8080/uniyx");
    key(&mut state, KeyCode::Backspace);
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddMcpPreset {
            preset_id: "unity".into(),
            scope: ConnectScope::Global,
            install: false,
            url: Some("http://localhost:8080/uniy".into()),
        }]
    );

    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Char('u'));
    state.handle_paste("ftp://nope\n");
    key(&mut state, KeyCode::Enter);
    assert!(actions(&mut state).is_empty());
    assert!(render(&state, 140, 40).contains("Enter an http://"));
    key(&mut state, KeyCode::Esc);
    assert!(matches!(
        state.connect_ui.confirm,
        Some(ConnectConfirm::AddPreset { url: None, .. })
    ));
    key(&mut state, KeyCode::Esc);
    assert!(state.connect_ui.confirm.is_none());
    assert!(actions(&mut state).is_empty());
}

#[test]
fn project_scope_requires_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    key(&mut state, KeyCode::Char('s'));
    assert_eq!(state.connect_ui.scope, ConnectScope::Project);
    key(&mut state, KeyCode::Char('s'));
    assert_eq!(state.connect_ui.scope, ConnectScope::Global);
    key(&mut state, KeyCode::Char('s'));
    state.handle_event(TuiEvent::ConnectUpdated(Box::default()));
    assert_eq!(state.connect_ui.scope, ConnectScope::Global);
    key(&mut state, KeyCode::Char('s'));
    assert_eq!(state.connect_ui.scope, ConnectScope::Global);
    assert!(matches!(state.connect_ui.notice, Some((false, _))));
}

#[test]
fn custom_mcp_form_parses_http_and_stdio_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    key(&mut state, KeyCode::Char('n'));
    type_text(&mut state, "remote.api");
    key(&mut state, KeyCode::Tab);
    type_text(&mut state, "https://example.com/mcp");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddMcpCustom {
            name: "remote.api".into(),
            scope: ConnectScope::Global,
            target: ConnectMcpTarget::Http {
                url: "https://example.com/mcp".into()
            },
        }]
    );
    assert!(state.connect_ui.form.is_none());

    key(&mut state, KeyCode::Char('s'));
    key(&mut state, KeyCode::Char('n'));
    type_text(&mut state, "local");
    key(&mut state, KeyCode::Down);
    type_text(&mut state, "node  server.js --portx");
    key(&mut state, KeyCode::Backspace);
    key(&mut state, KeyCode::Up);
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddMcpCustom {
            name: "local".into(),
            scope: ConnectScope::Project,
            target: ConnectMcpTarget::Stdio {
                command: "node".into(),
                args: vec!["server.js".into(), "--port".into()],
            },
        }]
    );

    for (name, target) in [
        ("-bad", "node"),
        (".bad", "node"),
        ("has space", "node"),
        ("", "node"),
        ("ok", "   "),
        ("ok", "http://"),
    ] {
        key(&mut state, KeyCode::Char('n'));
        type_text(&mut state, name);
        key(&mut state, KeyCode::Tab);
        type_text(&mut state, target);
        key(&mut state, KeyCode::Enter);
        let form = state.connect_ui.form.as_ref().expect("form stays open");
        assert!(form.error.is_some(), "{name:?} {target:?}");
        key(&mut state, KeyCode::Esc);
        assert!(actions(&mut state).is_empty());
    }
}

#[test]
fn mcp_removal_is_two_step_and_uses_the_server_scope() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Mcp, preset_row("blender"));
    key(&mut state, KeyCode::Char('d'));
    assert!(state.connect_ui.confirm.is_none());
    assert!(state.connect_ui.notice.is_some());

    go_to(&mut state, ConnectTab::Mcp, preset_row("godot"));
    key(&mut state, KeyCode::Char('d'));
    // A second `d` must not confirm.
    key(&mut state, KeyCode::Char('d'));
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectRemoveMcp {
            name: "godot".into(),
            scope: ConnectScope::Project,
        }]
    );

    // Enter on a custom row only shows detail; `t` reconnects.
    go_to(&mut state, ConnectTab::Mcp, 8);
    key(&mut state, KeyCode::Enter);
    assert!(state.connect_ui.confirm.is_none());
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Char('t'));
    assert_eq!(actions(&mut state), [DashboardAction::ConnectReconnectMcp]);
}

#[test]
fn control_chords_never_act() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Remotes, 0);
    state.handle_key(KeyCode::Char('d'), KeyModifiers::CONTROL, VIEWPORT);
    state.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL, VIEWPORT);
    assert!(state.connect_ui.confirm.is_none());
    assert!(actions(&mut state).is_empty());
}

fn app_row(app: meh_core::App) -> usize {
    meh_core::App::ALL.iter().position(|a| *a == app).unwrap()
}

#[test]
fn apps_set_up_through_confirmation_and_each_uses_its_own_link() {
    use meh_core::App;
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Apps, app_row(App::T3Code));
    let screen = render(&state, 140, 40);
    for text in [
        "T3 Code",
        "ACP agent",
        "OpenCode",
        "MCP server",
        "Orca",
        "terminal agent",
    ] {
        assert!(screen.contains(text), "{text}\n{screen}");
    }

    // Enter on an app with a settings file asks first, then emits the setup action.
    key(&mut state, KeyCode::Enter);
    assert!(matches!(
        state.connect_ui.confirm,
        Some(ConnectConfirm::SetupApp {
            app: App::T3Code,
            remove: false,
            ..
        })
    ));
    assert!(actions(&mut state).is_empty());
    let screen = render(&state, 140, 40);
    assert!(screen.contains("/opt/meh --acp"), "{screen}");
    key(&mut state, KeyCode::Char('y'));
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectSetupApp {
            app: App::T3Code,
            remove: false
        }]
    );

    // Removing needs an existing entry.
    key(&mut state, KeyCode::Char('d'));
    assert!(state.connect_ui.confirm.is_none());
    assert!(state.connect_ui.notice.as_ref().is_some_and(|(ok, _)| !ok));
    go_to(&mut state, ConnectTab::Apps, app_row(App::Zed));
    key(&mut state, KeyCode::Char('d'));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectSetupApp {
            app: App::Zed,
            remove: true
        }]
    );

    // OpenCode is an MCP client: set up through its file, but no ACP handshake.
    go_to(&mut state, ConnectTab::Apps, app_row(App::OpenCode));
    assert!(render(&state, 140, 40).contains("mcp serve"));
    key(&mut state, KeyCode::Char('t'));
    assert!(actions(&mut state).is_empty());
    assert!(!state.connect_ui.acp_testing);

    // Orca keeps agents in its own UI: Enter posts the steps instead of writing anything.
    go_to(&mut state, ConnectTab::Apps, app_row(App::Orca));
    state.timeline.clear();
    key(&mut state, KeyCode::Enter);
    assert!(state.connect_ui.confirm.is_none());
    assert!(actions(&mut state).is_empty());
    let TimelineEntry::System(text) = last_entry(&state) else {
        panic!("expected setup steps");
    };
    assert!(
        text.contains("Add custom agent") && text.contains("\"orca\": true"),
        "{text}"
    );
    key(&mut state, KeyCode::Char('d'));
    assert!(state.connect_ui.confirm.is_none());

    // `t` tests meh --acp from any ACP app, once at a time.
    go_to(&mut state, ConnectTab::Apps, app_row(App::Zed));
    key(&mut state, KeyCode::Char('t'));
    key(&mut state, KeyCode::Char('t'));
    assert_eq!(actions(&mut state), [DashboardAction::TestAcpBridge]);
    assert!(render(&state, 140, 40).contains("running…"));
}

#[test]
fn agents_tab_adds_validates_and_removes() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Agents, 0);
    for (id, command) in [
        ("-x", "agent"),
        ("a.b", "agent"),
        ("ok", ""),
        ("gemini", "g"),
    ] {
        key(&mut state, KeyCode::Char('n'));
        type_text(&mut state, id);
        key(&mut state, KeyCode::Tab);
        type_text(&mut state, command);
        key(&mut state, KeyCode::Enter);
        assert!(
            state.connect_ui.form.as_ref().unwrap().error.is_some(),
            "{id}"
        );
        key(&mut state, KeyCode::Esc);
    }
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Char('n'));
    type_text(&mut state, "codex_1");
    key(&mut state, KeyCode::Tab);
    type_text(&mut state, "codex acp --stdio");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddAcpAgent {
            id: "codex_1".into(),
            command: "codex".into(),
            args: vec!["acp".into(), "--stdio".into()],
        }]
    );
    key(&mut state, KeyCode::Char('d'));
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Char('y'));
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectRemoveAcpAgent {
            id: "gemini".into()
        }]
    );
}

#[test]
fn slash_app_and_agent_commands_open_confirmations() {
    use meh_core::App;
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    key(&mut state, KeyCode::Esc);
    run_command(&mut state, "/connect app setup zed");
    actions(&mut state);
    assert_eq!(state.connect_ui.tab, ConnectTab::Apps);
    assert_eq!(state.connect_ui.selected, app_row(App::Zed));
    assert!(matches!(
        state.connect_ui.confirm,
        Some(ConnectConfirm::SetupApp {
            app: App::Zed,
            remove: false,
            ..
        })
    ));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectSetupApp {
            app: App::Zed,
            remove: false
        }]
    );
    key(&mut state, KeyCode::Esc);

    run_command(&mut state, "/connect agent remove gemini");
    actions(&mut state);
    assert!(matches!(
        state.connect_ui.confirm,
        Some(ConnectConfirm::RemoveAgent { ref id }) if id == "gemini"
    ));
    key(&mut state, KeyCode::Esc);
    key(&mut state, KeyCode::Esc);

    run_command(&mut state, "/connect app setup nope");
    assert!(matches!(last_entry(&state), TimelineEntry::Error(t) if t.contains("Unknown app")));

    // Before the first snapshot the request waits for the data instead of failing.
    let mut fresh = isolated_app(dir.path());
    run_command(&mut fresh, "/connect app remove zed");
    assert!(fresh.connect_ui.confirm.is_none());
    fresh.handle_event(TuiEvent::ConnectUpdated(Box::new(snapshot())));
    assert!(matches!(
        fresh.connect_ui.confirm,
        Some(ConnectConfirm::SetupApp {
            app: App::Zed,
            remove: true,
            ..
        })
    ));
}

/// Fill the remote form; `port` and `mode` replace the prefilled defaults when given.
fn fill_remote(state: &mut AppState, id: &str, target: &str, port: Option<&str>, mode: &str) {
    key(state, KeyCode::Char('n'));
    type_text(state, id);
    key(state, KeyCode::Tab);
    type_text(state, target);
    key(state, KeyCode::Tab);
    if let Some(port) = port {
        key(state, KeyCode::Backspace);
        key(state, KeyCode::Backspace);
        type_text(state, port);
    }
    key(state, KeyCode::Tab);
    key(state, KeyCode::Tab);
    if !mode.is_empty() {
        for _ in 0..3 {
            key(state, KeyCode::Backspace);
        }
        type_text(state, mode);
    }
}

#[test]
fn remote_form_rejects_unsafe_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Remotes, 0);
    for (id, target, port, mode) in [
        ("web", "-oProxyCommand=x@host", None, ""),
        ("web", "user@-oProxyCommand=x", None, ""),
        ("web", "nohost", None, ""),
        ("web", "u@host", Some("0"), ""),
        ("web", "u@host", Some("ssh"), ""),
        ("web", "u@host", Some("70000"), ""),
        ("web", "u@host", None, "yolo"),
        ("-bad", "u@host", None, ""),
        ("prod", "u@host", None, ""),
    ] {
        fill_remote(&mut state, id, target, port, mode);
        key(&mut state, KeyCode::Enter);
        let form = state.connect_ui.form.as_ref().expect("form stays open");
        assert!(form.error.is_some(), "{id} {target} {port:?} {mode}");
        assert!(state.connect_ui.confirm.is_none());
        key(&mut state, KeyCode::Esc);
        assert!(actions(&mut state).is_empty());
    }
}

#[test]
fn remote_form_adds_with_ask_default_and_confirms_allow() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Remotes, 0);
    fill_remote(&mut state, "web", "deploy@web.example.com", None, "");
    key(&mut state, KeyCode::Enter);
    let expected = RemoteHostConfig::new("web", "deploy", "web.example.com");
    assert_eq!(expected.access_mode, RemoteAccessMode::Ask);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddRemote(expected)]
    );

    key(&mut state, KeyCode::Char('n'));
    type_text(&mut state, "db");
    key(&mut state, KeyCode::Tab);
    type_text(&mut state, "root@db");
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Backspace);
    key(&mut state, KeyCode::Backspace);
    type_text(&mut state, "2222");
    key(&mut state, KeyCode::Tab);
    type_text(&mut state, "~/.ssh/id_db");
    key(&mut state, KeyCode::Tab);
    for _ in 0..3 {
        key(&mut state, KeyCode::Backspace);
    }
    type_text(&mut state, "allow");
    key(&mut state, KeyCode::Enter);
    assert!(actions(&mut state).is_empty());
    assert!(render(&state, 140, 40).contains("Allow lets remote_exec auto-run on root@db:2222"));
    // Cancelling returns to the filled form.
    key(&mut state, KeyCode::Esc);
    assert!(state.connect_ui.confirm.is_none());
    assert!(state.connect_ui.form.is_some());
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Char('y'));
    let mut expected = RemoteHostConfig::new("db", "root", "db");
    expected.port = 2222;
    expected.identity_file = Some("~/.ssh/id_db".into());
    expected.access_mode = RemoteAccessMode::Allow;
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectAddRemote(expected)]
    );
    assert!(state.connect_ui.form.is_none());
}

#[test]
fn remote_mode_cycle_test_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Remotes, 0);
    key(&mut state, KeyCode::Char('m'));
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectSetRemoteMode {
            id: "prod".into(),
            mode: RemoteAccessMode::ReadOnly,
        }]
    );

    let mut data = snapshot();
    data.remotes[0].access_mode = RemoteAccessMode::ReadOnly;
    data.remotes[1].access_mode = RemoteAccessMode::Allow;
    state.handle_event(TuiEvent::ConnectUpdated(Box::new(data)));
    key(&mut state, KeyCode::Char('m'));
    assert!(actions(&mut state).is_empty());
    assert!(render(&state, 140, 40).contains("Allow lets remote_exec auto-run on"));
    key(&mut state, KeyCode::Char('n'));
    assert!(state.connect_ui.confirm.is_none());
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Char('m'));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectSetRemoteMode {
            id: "prod".into(),
            mode: RemoteAccessMode::Allow,
        }]
    );

    // Leaving Allow needs no confirmation.
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Char('m'));
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectSetRemoteMode {
            id: "lab".into(),
            mode: RemoteAccessMode::Ask,
        }]
    );

    key(&mut state, KeyCode::Char('t'));
    key(&mut state, KeyCode::Char('t'));
    assert_eq!(
        actions(&mut state),
        [DashboardAction::TestRemote { id: "lab".into() }]
    );
    assert!(state.connect_ui.remote_testing.contains("lab"));

    key(&mut state, KeyCode::Char('d'));
    assert!(actions(&mut state).is_empty());
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectRemoveRemote { id: "lab".into() }]
    );
}

#[test]
fn slash_shortcuts_that_dispatch_directly() {
    let dir = tempfile::tempdir().unwrap();
    let show = |section| DashboardAction::ShowConnect { section };
    for (command, expected) in [
        ("/connect list", show(ConnectSection::All)),
        ("/connect mcp", show(ConnectSection::Mcp)),
        ("/connect mcp list", show(ConnectSection::Mcp)),
        ("/connect app", show(ConnectSection::Apps)),
        ("/connect app list", show(ConnectSection::Apps)),
        ("/connect app test", DashboardAction::TestAcpBridge),
        ("/connect agent", show(ConnectSection::Agents)),
        ("/connect agents list", show(ConnectSection::Agents)),
        ("/connect remote", show(ConnectSection::Remotes)),
        ("/connect remote list", show(ConnectSection::Remotes)),
        (
            "/conn remote test prod",
            DashboardAction::TestRemote { id: "prod".into() },
        ),
    ] {
        let mut state = isolated_app(dir.path());
        run_command(&mut state, command);
        assert_eq!(actions(&mut state), [expected], "{command}");
        assert_eq!(state.modal, ActiveModal::None, "{command}");
    }
}

#[test]
fn slash_mcp_add_and_remove_only_open_confirmations() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = isolated_app(dir.path());
    run_command(&mut state, "/connect mcp add filesystem");
    assert_eq!(state.modal, ActiveModal::Connect);
    assert_eq!(state.connect_ui.tab, ConnectTab::Mcp);
    assert_eq!(state.connect_ui.selected, preset_row("filesystem"));
    assert!(matches!(
        state.connect_ui.confirm,
        Some(ConnectConfirm::AddPreset {
            preset_id: "filesystem",
            install: false,
            ..
        })
    ));
    assert_eq!(actions(&mut state), [DashboardAction::RefreshConnect]);
    let root = dir.path().display().to_string();
    assert!(crate::connect_modal::preset_command(
        &state,
        meh_core::mcp_connector("filesystem").unwrap()
    )
    .ends_with(&root));

    let mut state = isolated_app(dir.path());
    run_command(&mut state, "/connect mcp add nope");
    assert_eq!(state.modal, ActiveModal::None);
    assert!(actions(&mut state).is_empty());
    assert!(matches!(last_entry(&state), TimelineEntry::Error(_)));

    let mut state = isolated_app(dir.path());
    state.handle_event(TuiEvent::ConnectUpdated(Box::new(snapshot())));
    run_command(&mut state, "/connect mcp remove my-server");
    assert_eq!(state.connect_ui.selected, 8);
    assert_eq!(actions(&mut state), [DashboardAction::RefreshConnect]);
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectRemoveMcp {
            name: "my-server".into(),
            scope: ConnectScope::Global,
        }]
    );
    key(&mut state, KeyCode::Esc);
    run_command(&mut state, "/connect mcp remove ghost");
    assert_eq!(state.modal, ActiveModal::Connect);
    assert!(state.connect_ui.confirm.is_none());
    assert!(matches!(state.connect_ui.notice, Some((false, _))));

    // Before the first snapshot the confirmation opens once the data arrives.
    let mut state = isolated_app(dir.path());
    run_command(&mut state, "/connect mcp remove godot");
    assert!(state.connect_ui.confirm.is_none());
    assert!(state.connect_ui.notice.is_some());
    state.handle_event(TuiEvent::ConnectUpdated(Box::new(snapshot())));
    assert!(matches!(
        state.connect_ui.confirm,
        Some(ConnectConfirm::RemoveMcp { .. })
    ));
}

#[test]
fn slash_remote_remove_and_unknown_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = isolated_app(dir.path());
    state
        .config
        .remotes
        .push(RemoteHostConfig::new("cfg", "u", "h"));
    run_command(&mut state, "/connect remote remove cfg");
    assert_eq!(state.modal, ActiveModal::Connect);
    assert_eq!(state.connect_ui.tab, ConnectTab::Remotes);
    assert_eq!(actions(&mut state), [DashboardAction::RefreshConnect]);
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        actions(&mut state),
        [DashboardAction::ConnectRemoveRemote { id: "cfg".into() }]
    );

    state.handle_event(TuiEvent::ConnectUpdated(Box::new(snapshot())));
    key(&mut state, KeyCode::Esc);
    run_command(&mut state, "/connect remote remove lab");
    assert_eq!(state.connect_ui.selected, 1);
    key(&mut state, KeyCode::Esc);
    key(&mut state, KeyCode::Esc);
    actions(&mut state);
    run_command(&mut state, "/connect remote remove ghost");
    assert!(state.connect_ui.confirm.is_none());
    assert!(state.connect_ui.notice.is_some());

    for command in [
        "/connect bogus",
        "/connect mcp add",
        "/connect mcp remove",
        "/connect remote test",
        "/connect remote remove",
        "/connect list extra",
    ] {
        let mut state = isolated_app(dir.path());
        run_command(&mut state, command);
        assert!(actions(&mut state).is_empty(), "{command}");
        assert_eq!(state.modal, ActiveModal::None, "{command}");
        let TimelineEntry::Error(text) = last_entry(&state) else {
            panic!("{command} should report usage");
        };
        assert!(text.starts_with("Usage: /connect"), "{text}");
    }
}

fn completions(state: &mut AppState, input: &str) -> Vec<String> {
    state.input = input.into();
    state.input_cursor = input.len();
    state.refresh_completion();
    state.completion.popup.as_ref().map_or_else(Vec::new, |p| {
        p.suggestions.iter().map(|s| s.label.clone()).collect()
    })
}

#[test]
fn completion_covers_every_level() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = isolated_app(dir.path());
    state
        .config
        .remotes
        .push(RemoteHostConfig::new("cfg", "u", "h"));
    assert_eq!(
        completions(&mut state, "/connect "),
        ["list", "mcp", "app", "agent", "remote"]
    );
    assert_eq!(
        completions(&mut state, "/conn mcp "),
        ["list", "add", "remove"]
    );
    let ids: Vec<_> = meh_core::MCP_CONNECTOR_CATALOG
        .iter()
        .map(|e| e.id.to_string())
        .collect();
    assert_eq!(completions(&mut state, "/connect mcp add "), ids);
    assert!(completions(&mut state, "/connect mcp remove ").is_empty());
    assert_eq!(
        completions(&mut state, "/connect app "),
        ["list", "setup", "remove", "test"]
    );
    let all_apps: Vec<_> = meh_core::App::ALL.iter().map(|a| a.id()).collect();
    assert_eq!(completions(&mut state, "/connect app setup "), all_apps);
    // Apps set up in their own UI have nothing meh could remove.
    assert_eq!(
        completions(&mut state, "/connect app remove "),
        ["t3-code", "zed", "jetbrains", "opencode"]
    );
    assert_eq!(
        completions(&mut state, "/connect agent "),
        ["list", "add", "remove"]
    );
    assert_eq!(
        completions(&mut state, "/connect remote "),
        ["list", "test", "remove"]
    );
    assert_eq!(completions(&mut state, "/connect remote test "), ["cfg"]);

    state.handle_event(TuiEvent::ConnectUpdated(Box::new(snapshot())));
    assert_eq!(
        completions(&mut state, "/connect mcp remove "),
        ["godot", "my-server"]
    );
    for verb in ["test", "remove"] {
        assert_eq!(
            completions(&mut state, &format!("/integrations remote {verb} ")),
            ["prod", "lab"]
        );
    }
}

#[test]
fn events_update_data_results_and_notices() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = hub(dir.path());
    assert_eq!(state.connect, snapshot());
    go_to(&mut state, ConnectTab::Apps, 0);
    key(&mut state, KeyCode::Char('t'));
    state.timeline.clear();
    let ok = ConnectTestResult {
        ok: true,
        message: "handshake ok".into(),
        elapsed_ms: Some(12),
    };
    state.handle_event(TuiEvent::ConnectAcpTestResult(ok.clone()));
    assert!(!state.connect_ui.acp_testing);
    assert_eq!(state.connect_ui.acp_test, Some(ok));
    assert!(state.timeline.is_empty(), "shown inside the modal");
    assert!(render(&state, 140, 40).contains("handshake ok (12 ms)"));

    go_to(&mut state, ConnectTab::Remotes, 0);
    key(&mut state, KeyCode::Char('t'));
    key(&mut state, KeyCode::Esc);
    let failed = ConnectTestResult {
        ok: false,
        message: "auth rejected".into(),
        elapsed_ms: None,
    };
    state.handle_event(TuiEvent::ConnectRemoteTestResult {
        id: "prod".into(),
        result: failed.clone(),
    });
    assert!(state.connect_ui.remote_testing.is_empty());
    assert_eq!(state.connect_ui.remote_tests.get("prod"), Some(&failed));
    assert!(
        matches!(last_entry(&state), TimelineEntry::Error(t) if t.contains("auth rejected")),
        "closed modal reports to the timeline"
    );

    state.connect_ui.pending = Some("Saving…".into());
    state.handle_event(TuiEvent::ConnectNotice {
        ok: true,
        message: "saved".into(),
    });
    assert!(state.connect_ui.pending.is_none());
    assert_eq!(state.connect_ui.notice, Some((true, "saved".into())));
    assert_eq!(last_entry(&state), &TimelineEntry::System("saved".into()));
    state.handle_event(TuiEvent::ConnectNotice {
        ok: false,
        message: "write failed".into(),
    });
    assert_eq!(
        last_entry(&state),
        &TimelineEntry::Error("write failed".into())
    );

    // Results of remotes that disappeared are dropped.
    state.handle_event(TuiEvent::ConnectUpdated(Box::default()));
    assert!(state.connect_ui.remote_tests.is_empty());
}

#[test]
fn renders_every_tab_form_and_confirm_at_both_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let sizes = [(60, 20), (140, 40), (20, 6), (4, 3)];
    let check = |state: &AppState| {
        for (width, height) in sizes {
            render(state, width, height);
        }
    };
    let mut empty = isolated_app(dir.path());
    run_command(&mut empty, "/connect");
    for _ in 0..ConnectTab::ALL.len() {
        check(&empty);
        key(&mut empty, KeyCode::Right);
    }

    let mut state = hub(dir.path());
    go_to(&mut state, ConnectTab::Apps, 0);
    check(&state);
    key(&mut state, KeyCode::Enter);
    check(&state);
    assert!(render(&state, 60, 20).contains("Confirm"));
    key(&mut state, KeyCode::Esc);
    for (tab, title) in [
        (ConnectTab::Mcp, "Playwright"),
        (ConnectTab::Agents, "gemini"),
        (ConnectTab::Remotes, "[Ask]"),
    ] {
        go_to(&mut state, tab, 0);
        check(&state);
        for (width, height) in [(60, 20), (140, 40)] {
            let screen = render(&state, width, height);
            assert!(screen.contains(title), "{screen}");
            assert!(screen.contains("Tools (MCP)"), "{screen}");
        }
        key(&mut state, KeyCode::Char('n'));
        check(&state);
        assert!(render(&state, 60, 20).contains("Esc discard"));
        key(&mut state, KeyCode::Esc);
        go_to(&mut state, tab, 1);
        key(&mut state, KeyCode::Char('d'));
        check(&state);
        if state.connect_ui.confirm.is_some() {
            assert!(render(&state, 60, 20).contains("Confirm"));
            key(&mut state, KeyCode::Esc);
        }
    }
    go_to(&mut state, ConnectTab::Mcp, preset_row("playwright"));
    key(&mut state, KeyCode::Enter);
    check(&state);
    let screen = render(&state, 60, 20);
    assert!(screen.contains("npx -y @playwright/mcp@latest"), "{screen}");
    key(&mut state, KeyCode::Esc);
    go_to(&mut state, ConnectTab::Mcp, preset_row("unity"));
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Char('u'));
    type_text(&mut state, "http://localhost:1/mcp");
    check(&state);
    assert!(render(&state, 60, 20).contains("http://localhost:1/mcp"));
}
