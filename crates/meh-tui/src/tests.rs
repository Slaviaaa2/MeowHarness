use super::*;
use meh_core::{AuthMethod, ProviderConfig, ProviderKind, ResetEventKind};
use ratatui::{
    backend::{Backend, TestBackend},
    buffer::{Buffer, Cell},
    layout::Position,
    style::Modifier,
};
use tempfile::tempdir;

const VIEWPORT: Rect = Rect::new(0, 0, 100, 26);

fn app(config: AppConfig) -> AppState {
    let mut state = AppState::new(config);
    state.light_terminal = false;
    state
}

fn terminal() -> Terminal<TestBackend> {
    Terminal::new(TestBackend::new(VIEWPORT.width, VIEWPORT.height)).unwrap()
}

fn draw<'a>(terminal: &'a mut Terminal<TestBackend>, state: &AppState) -> &'a Buffer {
    terminal.draw(|frame| draw_ui(frame, state)).unwrap();
    terminal.backend().buffer()
}

fn text(buffer: &Buffer) -> String {
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn cell<'a>(buffer: &'a Buffer, value: &str) -> &'a Cell {
    for row in buffer.content.chunks(usize::from(buffer.area.width)) {
        for (index, current) in row.iter().enumerate() {
            let matches = row[index..]
                .iter()
                .map(Cell::symbol)
                .zip(value.chars())
                .take_while(|(symbol, ch)| {
                    let mut chars = symbol.chars();
                    chars.next() == Some(*ch) && chars.next().is_none()
                })
                .count();
            if matches == value.chars().count() {
                return current;
            }
        }
    }
    panic!("{value:?} is missing from:\n{}", text(buffer));
}

fn key(state: &mut AppState, code: KeyCode) {
    state.handle_key(code, KeyModifiers::NONE, VIEWPORT);
}

fn type_text(state: &mut AppState, text: &str) {
    for ch in text.chars() {
        key(state, KeyCode::Char(ch));
    }
}

#[test]
fn main_layout_shows_provider_model_mode_and_theme() {
    let mut config = AppConfig::default();
    config.providers.push(ProviderConfig {
        id: "local".into(),
        display_name: "Local provider".into(),
        kind: ProviderKind::OpenAiCompat,
        enabled: true,
        base_url: None,
        default_model: Some("test-model".into()),
        command: None,
        args: vec![],
        auth_method: AuthMethod::ApiKey,
        reset_ticket_supported: false,
    });
    config.general.default_provider = Some("local".into());
    config.general.default_permission_mode = "auto_approve".into();
    let state = app(config);
    let buffer = text(draw(&mut terminal(), &state));
    for label in [
        "Meow Harness",
        "Providers: 1",
        "Auto Approve",
        "✻ Welcome to Meow Harness",
        "Composer",
        "Type a message",
        "/theme style",
        "Latest",
        "pgup/pgdn scroll",
    ] {
        assert!(buffer.contains(label), "missing {label:?}:\n{buffer}");
    }
    assert!(!buffer.contains("Session Timeline"), "{buffer}");
    // Header, welcome box, and status bar.
    assert_eq!(buffer.matches("local:test-model").count(), 3, "{buffer}");
}

#[test]
fn page_keys_scroll_wrapped_markdown_and_tool_cards() {
    let mut state = app(AppConfig::default());
    let mut terminal = terminal();
    state.handle_event(TuiEvent::Entry(TimelineEntry::User(
        "First question".into(),
    )));
    state.handle_event(TuiEvent::AssistantDelta(
        "# Answer\n\n**Bold** and `inline`\n\n```ru".into(),
    ));
    state.handle_event(TuiEvent::AssistantDelta(
        "st\n    let answer = 42;\n".into(),
    ));
    state.handle_event(TuiEvent::AssistantDelta("```".into()));
    state.handle_event(TuiEvent::Entry(TimelineEntry::ToolCall {
        name: "Read".into(),
        detail: "src/lib.rs".into(),
    }));
    state.handle_event(TuiEvent::Entry(TimelineEntry::System(
        (0..26).map(|i| format!("Notice {i}\n")).collect::<String>()
            + &"long wrapped line ".repeat(12)
            + "newest contents",
    )));
    let latest = text(draw(&mut terminal, &state));
    assert!(latest.contains("newest contents"));
    assert!(!latest.contains("First question"));

    for _ in 0..4 {
        key(&mut state, KeyCode::PageUp);
    }
    let scrolled = draw(&mut terminal, &state);
    let rendered = text(scrolled);
    for content in [
        "First question",
        "Answer",
        "Bold and inline",
        "rust",
        "    let answer = 42;",
        "⏺ Read(src/lib.rs)",
        "src/lib.rs",
        "↑",
    ] {
        assert!(
            rendered.contains(content),
            "missing {content:?}:\n{rendered}"
        );
    }
    assert!(!rendered.contains("newest contents"));
    assert!(!rendered.contains("```"));
    assert!(cell(scrolled, "Bold").modifier.contains(Modifier::BOLD));
    assert_eq!(cell(scrolled, "let answer").bg, state.palette().code_bg);
    assert!(state.scroll_offset > 0);
    for _ in 0..4 {
        key(&mut state, KeyCode::PageDown);
    }
    assert_eq!(state.scroll_offset, 0);
    assert_eq!(text(draw(&mut terminal, &state)), latest);
}

#[test]
fn command_popup_supports_fuzzy_navigation_and_completion() {
    let mut state = app(AppConfig::default());
    let mut terminal = terminal();
    type_text(&mut state, "/");
    assert!(text(draw(&mut terminal, &state)).contains("› /login"));
    key(&mut state, KeyCode::Down);
    assert!(text(draw(&mut terminal, &state)).contains("› /providers"));
    key(&mut state, KeyCode::Up);
    assert!(text(draw(&mut terminal, &state)).contains("› /login"));
    key(&mut state, KeyCode::Esc);
    assert!(!text(draw(&mut terminal, &state)).contains("Commands ("));

    type_text(&mut state, "thm");
    let buffer = text(draw(&mut terminal, &state));
    assert!(buffer.contains("Commands ("));
    assert!(buffer.contains("› /theme"));
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.input, "/theme");
    assert_eq!(state.cursor(), 6);
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
}

#[test]
fn file_popup_completes_a_path_and_keeps_the_rest_of_the_composer() {
    let temp = tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/sample file.rs"), "").unwrap();
    std::fs::write(temp.path().join("src/simple.rs"), "").unwrap();
    let mut state = app(AppConfig::default());
    state.working_directory = temp.path().into();
    let mut terminal = terminal();
    type_text(&mut state, "Check @sml later");
    for _ in 0..6 {
        key(&mut state, KeyCode::Left);
    }
    let buffer = text(draw(&mut terminal, &state));
    assert!(buffer.contains("Files ("));
    assert!(buffer.contains("› src/sample file.rs"));
    key(&mut state, KeyCode::Down);
    assert!(text(draw(&mut terminal, &state)).contains("› src/simple.rs"));
    key(&mut state, KeyCode::Up);
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.input, "Check @\"src/sample file.rs\" later");
    assert_eq!(state.cursor(), "Check @\"src/sample file.rs\"".len());
    assert!(!text(draw(&mut terminal, &state)).contains("Files ("));

    for _ in 0..5 {
        key(&mut state, KeyCode::Left);
    }
    assert!(text(draw(&mut terminal, &state)).contains("› src/sample file.rs"));
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.input, "Check @\"src/sample file.rs\" later");
}

#[test]
fn composer_edits_graphemes_and_displays_the_cursor_in_terminal_cells() {
    let mut state = app(AppConfig::default());
    let mut terminal = terminal();
    type_text(&mut state, "a界e\u{301}z");
    key(&mut state, KeyCode::Left);
    key(&mut state, KeyCode::Backspace);
    assert_eq!(state.input, "a界z");
    key(&mut state, KeyCode::Home);
    key(&mut state, KeyCode::Delete);
    key(&mut state, KeyCode::Right);
    draw(&mut terminal, &state);
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    // Left border + "❯ " + one wide grapheme; the row above the bottom border and status bar.
    assert_eq!(cursor, Position::new(5, 23));
    key(&mut state, KeyCode::End);
    type_text(&mut state, "!");
    assert_eq!(state.input, "界z!");
}

#[test]
fn recovery_banner_stays_visible_then_expires_and_promotes_queued_toasts() {
    let mut state = app(AppConfig::default());
    let mut terminal = terminal();
    let event = ResetEvent::new(
        "local",
        ResetEventKind::SpecialDetected,
        "5h",
        "Quota restored",
        100,
    );
    state.handle_event(TuiEvent::Recovery(RecoveryAlert {
        provider_id: "local".into(),
        event,
        unexpected: true,
    }));
    state.handle_event(TuiEvent::Reset(ResetEvent::new(
        "remote",
        ResetEventKind::Scheduled5h,
        "5h",
        "Window ended",
        110,
    )));
    let buffer = draw(&mut terminal, &state);
    assert!(text(buffer).contains("local · Special / Detected"));
    assert!(!text(buffer).contains("remote"));
    let title = cell(buffer, "Reset Occurred!");
    assert_eq!(title.bg, state.palette().recovery_bg);
    assert!(title.modifier.contains(Modifier::BOLD));

    let deadline = state.active_toast.as_ref().unwrap().1;
    assert!(!state.update_toasts(deadline - Duration::from_millis(1)));
    assert!(state.update_toasts(deadline));
    assert!(text(draw(&mut terminal, &state)).contains("remote · 5h Reset"));
    key(&mut state, KeyCode::Esc);
    assert!(!text(draw(&mut terminal, &state)).contains("Reset Occurred!"));
}

#[test]
fn theme_slider_updates_preview_rgb_and_persists_when_enter_is_pressed() {
    let dir = tempdir().unwrap();
    let mut state = app(AppConfig::default());
    state.config_path = dir.path().join("config.toml");
    type_text(&mut state, "/theme");
    key(&mut state, KeyCode::Enter);
    let initial = state.config.theme.clone();
    key(&mut state, KeyCode::Down);
    assert_ne!(state.config.theme.preset, initial.preset);
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        AppConfig::load_from_path(&state.config_path).unwrap().theme,
        state.config.theme
    );
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Enter);
    let hue = state.config.theme.hue;
    key(&mut state, KeyCode::Right);
    assert_ne!(state.config.theme.hue, hue);
    key(&mut state, KeyCode::Esc);
    assert_eq!(state.config.theme.hue, hue);
}

#[test]
fn theme_save_failure_keeps_the_editor_open_and_esc_cancels() {
    let dir = tempdir().unwrap();
    let mut state = app(AppConfig::default());
    state.config_path = dir.path().into();
    let original = state.config.theme.clone();
    type_text(&mut state, "/theme");
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
    assert!(state.theme_error.is_some());
    key(&mut state, KeyCode::Esc);
    assert_eq!(state.config.theme, original);
}

#[test]
fn dashboard_quota_confirmation_logs_and_history() {
    use crate::dashboard::DashboardAction;
    use meh_core::{ResetTicket, UsageSnapshot};
    let mut state = app(AppConfig::default());
    state.dashboard.usage.push(UsageSnapshot {
        provider_id: "demo".into(),
        captured_at_unix: 1,
        windows: vec![],
        reset_tickets: vec![ResetTicket {
            id: "ticket".into(),
            label: "Bonus".into(),
            remaining_count: Some(1),
            eligible: true,
            note: None,
        }],
        source_note: None,
    });
    state.modal = ActiveModal::Usage;
    assert!(text(draw(&mut terminal(), &state)).contains("Bonus"));
    key(&mut state, KeyCode::Char('r'));
    assert!(text(draw(&mut terminal(), &state)).contains("Confirm ticket use?"));
    key(&mut state, KeyCode::Esc);
    assert!(state.dashboard.actions.is_empty());
    key(&mut state, KeyCode::Char('r'));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::UseResetTicket {
            provider_id: "demo".into(),
            ticket_id: "ticket".into()
        })
    );
    key(&mut state, KeyCode::Tab);
    assert!(text(draw(&mut terminal(), &state)).contains("Reset Event Log"));
    key(&mut state, KeyCode::Down);
    assert!(text(draw(&mut terminal(), &state)).contains("Manual Ticket"));
    state.modal = ActiveModal::History;
    state.dashboard.history.total_tokens.input_tokens = 123;
    assert!(text(draw(&mut terminal(), &state)).contains("Input 123"));
}

#[test]
fn login_selection_and_provider_selection() {
    use crate::dashboard::DashboardAction;
    let mut state = app(AppConfig::default());
    state.modal = ActiveModal::Login;
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Enter);
    // Anthropic-compatible opens on the API key with ID and model prefilled.
    let form = state.dashboard.login_form.as_ref().unwrap();
    assert_eq!(form.id, "anthropic");
    assert!(!form.model.is_empty());
    assert_eq!(state.dashboard.login_field, 3);
    type_text(&mut state, "hidden-key");
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.dashboard.login_field, 0);
    key(&mut state, KeyCode::BackTab);
    assert_eq!(state.dashboard.login_field, 3);
    assert!(!text(draw(&mut terminal(), &state)).contains("hidden-key"));
    key(&mut state, KeyCode::Enter);
    let action = state.dashboard.actions.pop_front().unwrap();
    assert!(matches!(action, DashboardAction::RegisterProvider(_)));
    assert!(!format!("{action:?}").contains("hidden-key"));
    state.config.providers.push(ProviderConfig {
        id: "p".into(),
        display_name: "Provider".into(),
        kind: ProviderKind::OpenAiCompat,
        enabled: true,
        base_url: None,
        default_model: None,
        command: None,
        args: vec![],
        auth_method: AuthMethod::ApiKey,
        reset_ticket_supported: false,
    });
    state.modal = ActiveModal::Providers;
    assert!(text(draw(&mut terminal(), &state)).contains("Provider"));
    // First Enter focuses the provider's model list; second Enter confirms the selected model.
    key(&mut state, KeyCode::Enter);
    assert!(state.dashboard.providers_focus_models);
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.config.general.default_provider.as_deref(), Some("p"));
    assert_eq!(state.modal, ActiveModal::None);
}

#[test]
fn modal_text_fields_accept_paste_and_editing_chords() {
    let mut state = app(AppConfig::default());
    state.modal = ActiveModal::Login;
    key(&mut state, KeyCode::Enter);
    // Bracketed paste lands in the focused API key field, trimmed of the copied newline.
    state.handle_paste("  sk-pasted-key-123\r\n");
    let form = state.dashboard.login_form.as_ref().unwrap();
    assert_eq!(form.secret, "sk-pasted-key-123");
    let screen = text(draw(&mut terminal(), &state));
    assert!(
        screen.contains("17 chars") && !screen.contains("sk-pasted"),
        "{screen}"
    );
    // Ctrl chords edit the field and never type their letter.
    state.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL, VIEWPORT);
    state.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(
        state.dashboard.login_form.as_ref().unwrap().secret,
        "sk-pasted-key-"
    );
    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(state.dashboard.login_form.as_ref().unwrap().secret, "");
    assert!(state.dashboard.actions.is_empty());

    // Other modal inputs take pastes too.
    state.modal = ActiveModal::Secrets;
    state.dashboard.secret_form = Some(dashboard::SecretSubmission::default());
    state.dashboard.secret_field = 1;
    state.handle_paste("token\n");
    assert_eq!(state.dashboard.secret_form.as_ref().unwrap().value, "token");
    state.modal = ActiveModal::Models;
    state.handle_paste("gpt");
    assert_eq!(state.dashboard.model_filter, "gpt");
    state.modal = ActiveModal::Shells;
    state.shells_ui.run_form = Some(String::new());
    state.handle_paste("echo a\necho b");
    assert_eq!(state.shells_ui.run_form.as_deref(), Some("echo a echo b"));
}

#[test]
fn chatgpt_login_dispatches_and_shows_timeline() {
    let mut state = app(AppConfig::default());
    state.modal = ActiveModal::Login;
    state.dashboard.login_template = 3;
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::None);
    assert!(matches!(
        state.dashboard.actions.pop_front(),
        Some(dashboard::DashboardAction::LoginTemplate(3))
    ));
    state.handle_event(TuiEvent::Entry(TimelineEntry::System(
        "Open this link to sign in".into(),
    )));
    assert!(text(draw(&mut terminal(), &state)).contains("Open this link"));
    state.modal = ActiveModal::Login;
    state.dashboard.login_form = Some(dashboard::LoginSubmission::default());
    state.handle_event(TuiEvent::OAuthProviderConfigured(ProviderConfig {
        id: "chatgpt".into(),
        display_name: "ChatGPT".into(),
        kind: ProviderKind::ChatGptOAuth,
        enabled: true,
        base_url: None,
        default_model: None,
        command: None,
        args: vec![],
        auth_method: AuthMethod::OAuthPkce,
        reset_ticket_supported: false,
    }));
    assert_eq!(state.modal, ActiveModal::Login);
    assert!(state.dashboard.login_form.is_some());
    assert_eq!(state.config.providers[0].id, "chatgpt");
}

#[test]
fn history_displays_sqlite_model_and_daily_aggregates() {
    use meh_storage::{HistoryStore, SqliteHistoryStore, TokenUsageEvent};
    let db = SqliteHistoryStore::open_in_memory().unwrap();
    for (day, tokens) in [(20_000, 4), (20_002, 12)] {
        db.record_token_event(&TokenUsageEvent {
            session_id: String::new(),
            provider_id: "provider-a".into(),
            model_id: "model-a".into(),
            usage: meh_core::TokenUsage {
                input_tokens: tokens,
                ..Default::default()
            },
            estimated_cost_usd: 0.01,
            covered_by_plan: false,
            recorded_at_unix: day * 86_400,
        })
        .unwrap();
    }
    let mut state = app(AppConfig::default());
    state.dashboard.update(crate::dashboard::DashboardData {
        history: db.history_summary().unwrap(),
        history_models: db.usage_by_model().unwrap(),
        history_daily: db.daily_usage().unwrap(),
        ..Default::default()
    });
    state.modal = ActiveModal::History;
    let output = text(draw(&mut terminal(), &state));
    assert!(output.contains("provider-a:model-a"), "{output}");
    assert!(output.contains("UTC 2024-10-04–2024-10-06"), "{output}");
    assert!(output.contains("peak 12"), "{output}");
    assert!(output.contains("▃▁█"), "{output}");
}

#[test]
fn tool_approval_shows_arguments_and_requires_explicit_answer() {
    let mut state = app(AppConfig::default());
    let (tx, rx) = std::sync::mpsc::channel();
    state.handle_event(TuiEvent::ToolApproval {
        name: "shell".into(),
        arguments: "{\n  \"command\": \"echo hello\"\n}".into(),
        reply: tx,
    });
    let display = text(draw(&mut terminal(), &state));
    assert!(display.contains("Allow Shell?"), "{display}");
    assert!(display.contains("$ echo hello"), "{display}");
    assert!(display.contains("1. Yes, allow once"), "{display}");
    // Navigation and unrelated keys never answer on their own.
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Char('x'),
    ] {
        key(&mut state, code);
    }
    assert!(rx.try_recv().is_err());
    key(&mut state, KeyCode::Char('y'));
    assert!(rx.recv().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    state.handle_event(TuiEvent::ToolApproval {
        name: "shell".into(),
        arguments: "{}".into(),
        reply: tx,
    });
    key(&mut state, KeyCode::Char('n'));
    assert!(!rx.recv().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    state.handle_event(TuiEvent::ToolApproval {
        name: "write_file".into(),
        arguments: "{}".into(),
        reply: tx,
    });
    key(&mut state, KeyCode::Esc);
    assert!(!rx.recv().unwrap());
}

#[test]
fn goal_command_requires_verification_and_dispatches_it() {
    let mut state = AppState::new(AppConfig::default());
    state.input = "/goal implement feature".into();
    state.submit_input();
    assert!(state.dashboard.actions.is_empty());
    assert!(
        matches!(state.timeline.last(), Some(TimelineEntry::System(message)) if message.contains("--verify"))
    );
    state.input = "/goal implement feature --verify cargo test".into();
    state.submit_input();
    assert!(
        matches!(state.dashboard.actions.pop_front(), Some(dashboard::DashboardAction::StartGoal { objective, verification }) if objective == "implement feature" && verification == "cargo test")
    );
}

#[test]
fn goal_resume_command_dispatches_saved_id() {
    let mut state = AppState::new(AppConfig::default());
    state.input = "/goal resume 36f9cf2c-8104-4e12-9f73-d9e1c0c328b0".into();
    state.submit_input();
    assert!(
        matches!(state.dashboard.actions.pop_front(), Some(dashboard::DashboardAction::ResumeGoal { id }) if id == "36f9cf2c-8104-4e12-9f73-d9e1c0c328b0")
    );
}

#[test]
fn session_handoff_is_visible_in_timeline() {
    let mut state = app(AppConfig::default());
    state.handle_event(TuiEvent::SessionHandoff {
        from: "peer".into(),
        summary: "finish verification".into(),
        files: vec!["src/main.rs".into()],
    });
    let rendered = text(draw(&mut terminal(), &state));
    assert!(rendered.contains("Handoff from session peer"));
    assert!(rendered.contains("finish verification"));
    assert!(rendered.contains("src/main.rs"));
}

#[test]
fn diff_and_undo_dispatch_to_session_worker() {
    let mut state = AppState::new(AppConfig::default());
    state.input = "/diff".into();
    state.submit_input();
    assert!(matches!(
        state.dashboard.actions.pop_front(),
        Some(dashboard::DashboardAction::ShowDiff)
    ));
    state.input = "/undo".into();
    state.submit_input();
    assert!(matches!(
        state.dashboard.actions.pop_front(),
        Some(dashboard::DashboardAction::Undo)
    ));
}

#[test]
fn records_external_ticket_only_with_explicit_arguments() {
    let mut state = AppState::new(AppConfig::default());
    state.input = "/usage record-ticket".into();
    state.submit_input();
    assert!(state.dashboard.actions.is_empty());
    state.input = "/usage record-ticket provider bonus used in dashboard".into();
    state.submit_input();
    assert!(
        matches!(state.dashboard.actions.pop_front(), Some(dashboard::DashboardAction::RecordExternalTicket { provider_id, label, note }) if provider_id == "provider" && label == "bonus" && note == "used in dashboard")
    );
}

fn provider(id: &str, enabled: bool, default_model: Option<&str>) -> ProviderConfig {
    ProviderConfig {
        id: id.into(),
        display_name: id.into(),
        kind: ProviderKind::OpenAiCompat,
        enabled,
        base_url: None,
        default_model: default_model.map(Into::into),
        command: None,
        args: vec![],
        auth_method: AuthMethod::ApiKey,
        reset_ticket_supported: false,
    }
}

fn model(id: &str) -> meh_core::ModelInfo {
    meh_core::model_info(id)
}

/// Active `local` provider, enabled `other`, and disabled `off`. Only `local` has listed models.
fn provider_app() -> AppState {
    let mut config = AppConfig::default();
    config
        .providers
        .push(provider("local", true, Some("test-model")));
    config
        .providers
        .push(provider("other", true, Some("o-model")));
    config
        .providers
        .push(provider("off", false, Some("parked")));
    config.general.default_provider = Some("local".into());
    let mut state = app(config);
    state
        .dashboard
        .models
        .insert("local".into(), vec![model("alpha"), model("beta")]);
    state
}

fn submit(state: &mut AppState, input: &str) {
    state.input = input.into();
    state.submit_input();
}

fn queued(state: &mut AppState) -> Vec<dashboard::DashboardAction> {
    state.dashboard.actions.drain(..).collect()
}

fn last_system(state: &AppState) -> String {
    match state.timeline.last() {
        Some(TimelineEntry::System(message)) => message.clone(),
        other => panic!("expected a system notice, found {other:?}"),
    }
}

fn provider_model<'a>(state: &'a AppState, id: &str) -> Option<&'a str> {
    state
        .config
        .providers
        .iter()
        .find(|p| p.id == id)?
        .default_model
        .as_deref()
}

#[test]
fn parse_resolves_every_builtin_name_and_alias_with_or_without_arguments() {
    for command in commands::BUILTIN_COMMANDS {
        for name in std::iter::once(command.name).chain(command.aliases.iter().copied()) {
            let bare = commands::parse(name).unwrap_or_else(|| panic!("{name} should parse"));
            assert_eq!(bare.definition.name, command.name, "{name}");
            assert!(bare.args.is_empty(), "{name}");

            let upper = commands::parse(&format!("  {}  Some Args ", name.to_ascii_uppercase()))
                .unwrap_or_else(|| panic!("upper-case {name} should parse"));
            assert_eq!(upper.definition.name, command.name, "{name}");
            assert_eq!(upper.args, "Some Args", "{name}");
        }
    }
    assert!(commands::parse("/unknown").is_none());
    assert!(commands::parse("plain prompt").is_none());
}

#[test]
fn clear_resets_timeline_and_queues_only_clear_action() {
    use crate::dashboard::DashboardAction;
    let mut state = app(AppConfig::default());
    state
        .timeline
        .push(TimelineEntry::User("old question".into()));
    state
        .timeline
        .push(TimelineEntry::Assistant("old answer".into()));
    submit(&mut state, "/clear");
    assert!(
        matches!(state.timeline.as_slice(), [TimelineEntry::System(message)] if message == "Conversation cleared.")
    );
    assert_eq!(queued(&mut state), vec![DashboardAction::ClearConversation]);
}

#[test]
fn model_without_arguments_opens_categorized_picker_modal() {
    let mut state = provider_app();
    submit(&mut state, "/model");
    assert_eq!(state.modal, ActiveModal::Models);
    let rendered = text(draw(&mut terminal(), &state));
    assert!(rendered.contains("▾ local"), "{rendered}");
    assert!(rendered.contains("local:alpha"), "{rendered}");
    assert!(rendered.contains("local:beta"), "{rendered}");
    assert!(state.dashboard.actions.is_empty());
}

#[test]
fn model_switches_active_provider_and_keeps_colons_in_model_ids() {
    let mut state = provider_app();
    submit(&mut state, "/model gamma");
    assert_eq!(provider_model(&state, "local"), Some("gamma"));
    assert_eq!(
        state.config.general.default_provider.as_deref(),
        Some("local")
    );
    assert_eq!(
        state.config.general.default_model.as_deref(),
        Some("local:gamma")
    );
    assert!(
        last_system(&state).starts_with("Model set to local:gamma."),
        "{}",
        last_system(&state)
    );

    submit(&mut state, "/model llama3:8b");
    assert_eq!(provider_model(&state, "local"), Some("llama3:8b"));
    assert_eq!(
        state.config.general.default_model.as_deref(),
        Some("local:llama3:8b")
    );
    assert_eq!(
        state.config.general.default_provider.as_deref(),
        Some("local")
    );
}

#[test]
fn model_prefix_switches_to_a_configured_provider() {
    let mut state = provider_app();
    submit(&mut state, "/m other:x");
    assert_eq!(
        state.config.general.default_provider.as_deref(),
        Some("other")
    );
    assert_eq!(
        state.config.general.default_model.as_deref(),
        Some("other:x")
    );
    assert_eq!(provider_model(&state, "other"), Some("x"));
    assert_eq!(provider_model(&state, "local"), Some("test-model"));
}

#[test]
fn model_prefix_naming_a_disabled_provider_is_rejected() {
    let mut state = provider_app();
    submit(&mut state, "/model off:x");
    assert!(last_system(&state).contains("disabled"));
    assert_eq!(provider_model(&state, "off"), Some("parked"));
    assert_eq!(
        state.config.general.default_provider.as_deref(),
        Some("local")
    );
    assert_eq!(provider_model(&state, "local"), Some("test-model"));
}

#[test]
fn model_outside_listed_models_still_switches_with_a_note() {
    let mut state = provider_app();
    submit(&mut state, "/model alpha");
    assert_eq!(last_system(&state), "Model set to local:alpha.");
    submit(&mut state, "/model zeta");
    assert_eq!(provider_model(&state, "local"), Some("zeta"));
    let message = last_system(&state);
    assert!(message.starts_with("Model set to local:zeta"), "{message}");
    assert!(
        message.ends_with(" (not in the provider's listed models)"),
        "{message}"
    );
}

#[test]
fn model_with_empty_model_after_prefix_shows_usage() {
    let mut state = provider_app();
    submit(&mut state, "/model other:");
    assert!(last_system(&state).starts_with("Usage: /model"));
    assert_eq!(provider_model(&state, "other"), Some("o-model"));
    assert!(state.dashboard.actions.is_empty());
}

#[test]
fn permissions_opens_modal_and_supports_cli_shortcuts() {
    use crate::dashboard::DashboardAction;
    use meh_core::{PermissionMode, PermissionPolicy};
    let dir = tempdir().unwrap();
    let mut state = app(AppConfig::default());
    state.config_path = dir.path().join("config.toml");

    submit(&mut state, "/permissions");
    assert_eq!(state.modal, ActiveModal::Permissions);
    let rendered = text(draw(&mut terminal(), &state));
    assert!(rendered.contains("Ask Me"), "{rendered}");
    assert!(rendered.contains("Auto Approve"), "{rendered}");
    assert!(rendered.contains("Full Access"), "{rendered}");
    key(&mut state, KeyCode::Esc);
    assert_eq!(state.modal, ActiveModal::None);

    submit(&mut state, "/mode auto-approve");
    assert_eq!(state.config.general.default_permission_mode, "auto_approve");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SetPermissionPolicy(
            PermissionPolicy::from_mode(PermissionMode::AutoApprove)
        )]
    );

    submit(&mut state, "/mode FULL_AUTO");
    assert_eq!(state.config.general.default_permission_mode, "full_access");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SetPermissionPolicy(
            PermissionPolicy::from_mode(PermissionMode::FullAccess)
        )]
    );

    submit(&mut state, "/mode bogus");
    assert!(last_system(&state).starts_with("Usage: /permissions"));
    assert_eq!(state.config.general.default_permission_mode, "full_access");
    assert!(queued(&mut state).is_empty());
}

#[test]
fn argument_free_commands_queue_their_actions() {
    use crate::dashboard::DashboardAction;
    let cases = [
        ("/skills", DashboardAction::ShowSkills { reload: false }),
        ("/sk reload", DashboardAction::ShowSkills { reload: true }),
        ("/SK RELOAD", DashboardAction::ShowSkills { reload: true }),
        ("/context", DashboardAction::ShowContext),
        ("/compact", DashboardAction::CompactConversation),
        ("/mcp", DashboardAction::ShowMcp),
        ("/acp", DashboardAction::ShowAcp),
        ("/diff", DashboardAction::ShowDiff),
        ("/undo", DashboardAction::Undo),
        ("/goal status", DashboardAction::ShowGoals),
        ("/g status", DashboardAction::ShowGoals),
    ];
    for (input, action) in cases {
        let mut state = app(AppConfig::default());
        submit(&mut state, input);
        assert_eq!(queued(&mut state), vec![action], "{input}");
    }
}

#[test]
fn agents_command_opens_modal_and_refreshes_runs() {
    let mut state = app(AppConfig::default());
    submit(&mut state, "/agents");
    assert_eq!(state.modal, ActiveModal::Agents);
    assert_eq!(queued(&mut state), vec![DashboardAction::RefreshSubagents]);
}

#[test]
fn agents_run_splits_provider_and_model_on_the_first_colon() {
    use crate::dashboard::DashboardAction;
    let mut state = app(AppConfig::default());
    submit(&mut state, "/agents run p:m:v hello world");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::RunSubagent {
            provider_id: "p".into(),
            model_id: Some("m:v".into()),
            prompt: "hello world".into(),
            role: None,
            worktree: false,
        }]
    );

    submit(&mut state, "/AGENTS Run q bare prompt");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::RunSubagent {
            provider_id: "q".into(),
            model_id: None,
            prompt: "bare prompt".into(),
            role: None,
            worktree: false,
        }]
    );

    submit(&mut state, "/agents run p");
    assert!(last_system(&state).starts_with("Usage: /agents ["));
    assert!(queued(&mut state).is_empty());
}

#[test]
fn goal_status_shows_goals_for_both_name_and_alias() {
    use crate::dashboard::DashboardAction;
    let mut state = app(AppConfig::default());
    submit(&mut state, "/goal status");
    submit(&mut state, "/g status");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::ShowGoals, DashboardAction::ShowGoals]
    );
}

#[test]
fn builtins_with_invalid_arguments_never_send_a_prompt() {
    let invalid = [
        "/clear foo",
        "/skills bogus",
        "/context x",
        "/compact x",
        "/mcp x",
        "/acp x",
        "/agents run",
        "/agents run p",
        "/agents foo",
        "/providers x",
        "/login x",
        "/help x",
        "/quit now",
        "/theme x",
        "/sessions x",
        "/history x",
        "/usage bogus",
        "/usage record-ticket",
        "/diff x",
        "/undo x",
        "/goal",
        "/goal resume",
        "/permissions a b",
        "/model other:",
        "/reload bogus",
    ];
    for input in invalid {
        let mut state = provider_app();
        submit(&mut state, input);
        assert!(queued(&mut state).is_empty(), "{input} queued an action");
        assert!(
            matches!(state.timeline.last(), Some(TimelineEntry::System(message)) if message.starts_with("Usage:")),
            "{input} did not show usage: {:?}",
            state.timeline.last()
        );
        assert!(!state.should_quit, "{input} quit");
    }
}

#[test]
fn modal_commands_resolve_case_insensitively() {
    let mut state = app(AppConfig::default());
    submit(&mut state, "/Providers");
    assert_eq!(state.modal, ActiveModal::Providers);
    assert!(queued(&mut state).is_empty());
}

#[test]
fn unknown_slash_text_is_still_sent_to_the_provider() {
    use crate::dashboard::DashboardAction;
    let mut state = provider_app();
    submit(&mut state, "/nope tell me");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::Complete {
            provider_id: "local".into(),
            model_id: "test-model".into(),
            prompt: "/nope tell me".into(),
        }]
    );
}

#[test]
fn login_templates_six_and_seven_open_forms_and_acp_requires_a_command() {
    use crate::dashboard::DashboardAction;
    let mut state = app(AppConfig::default());
    state.modal = ActiveModal::Login;
    for _ in 0..6 {
        key(&mut state, KeyCode::Down);
    }
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.login_form.as_ref().map(|f| f.template),
        Some(6)
    );
    key(&mut state, KeyCode::Esc);
    assert!(state.dashboard.login_form.is_none());
    assert_eq!(state.modal, ActiveModal::Login);

    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.login_form.as_ref().map(|f| f.template),
        Some(7)
    );
    // The ID is prefilled with an unused default.
    assert_eq!(state.dashboard.login_form.as_ref().unwrap().id, "acp");
    type_text(&mut state, "-agent");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.login_error.as_deref(),
        Some("An agent command is required.")
    );
    assert!(state.dashboard.actions.is_empty());

    key(&mut state, KeyCode::Tab);
    type_text(&mut state, "my-agent --stdio");
    key(&mut state, KeyCode::Enter);
    match state.dashboard.actions.pop_front() {
        Some(DashboardAction::RegisterProvider(submission)) => {
            assert_eq!(submission.template, 7);
            assert_eq!(submission.id, "acp-agent");
            assert_eq!(submission.endpoint, "my-agent --stdio");
        }
        other => panic!("expected RegisterProvider, found {other:?}"),
    }
}

#[test]
fn command_popup_completes_on_enter_and_argument_completion_works_for_models_and_permissions() {
    let mut state = provider_app();
    state
        .dashboard
        .models
        .insert("other".into(), vec![model("claude-sonnet-4-6")]);
    let mut term = terminal();

    // Enter completes partial slash command instead of submitting a broken string.
    type_text(&mut state, "/mo");
    assert!(text(draw(&mut term, &state)).contains("› /model"));
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.input, "/model");
    assert_eq!(state.modal, ActiveModal::None);

    // Typing a space after `/model` opens model_ref suggestions with pricing.
    type_text(&mut state, " son");
    let rendered = text(draw(&mut term, &state));
    assert!(rendered.contains("other:claude-sonnet-4-6"), "{rendered}");
    assert!(rendered.contains("$3/$15"), "{rendered}");
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.input, "/model other:claude-sonnet-4-6");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.config.general.default_model.as_deref(),
        Some("other:claude-sonnet-4-6")
    );

    // `/permissions ` suggests the 3 standard modes and Tab completes.
    type_text(&mut state, "/permissions auto");
    let rendered = text(draw(&mut term, &state));
    assert!(rendered.contains("auto-approve"), "{rendered}");
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.input, "/permissions auto-approve");
}

#[test]
fn model_picker_categorizes_shows_pricing_and_scrolls_on_small_viewport() {
    let dir = tempdir().unwrap();
    let mut config = AppConfig::default();
    config.providers.push(ProviderConfig {
        id: "claude".into(),
        display_name: "Claude".into(),
        kind: ProviderKind::ClaudeCli,
        enabled: true,
        base_url: None,
        default_model: Some("claude-sonnet-4-6".into()),
        command: None,
        args: vec![],
        auth_method: AuthMethod::CliSession,
        reset_ticket_supported: true,
    });
    config.providers.push(provider("big", true, Some("m-00")));
    let mut state = app(config);
    state.config_path = dir.path().join("config.toml");
    state.dashboard.models.insert(
        "big".into(),
        (0..24).map(|i| model(&format!("m-{i:02}"))).collect(),
    );

    submit(&mut state, "/model");
    assert_eq!(state.modal, ActiveModal::Models);

    // Render on a compact terminal to verify auto-follow scrolling and pricing info.
    let small = Rect::new(0, 0, 80, 15);
    let mut term = Terminal::new(TestBackend::new(small.width, small.height)).unwrap();
    let initial = text(draw(&mut term, &state));
    assert!(initial.contains("▾ claude"), "{initial}");
    assert!(initial.contains("$3/$15"), "{initial}");
    assert!(initial.contains("Input:  $3"), "{initial}");

    // Initial selection starts on active `claude:claude-sonnet-4-6` (prepended at index 0); 23 downs land on `big:m-18`.
    for _ in 0..23 {
        state.handle_key(KeyCode::Down, KeyModifiers::NONE, small);
    }
    let scrolled = text(draw(&mut term, &state));
    assert!(scrolled.contains("›   big:m-18"), "{scrolled}");

    // Enter selects and persists the provider:model ref.
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, small);
    assert_eq!(state.modal, ActiveModal::None);
    assert_eq!(
        state.config.general.default_model.as_deref(),
        Some("big:m-18")
    );
    let saved = AppConfig::load_from_path(&state.config_path).unwrap();
    assert_eq!(saved.general.default_model.as_deref(), Some("big:m-18"));
}

#[test]
fn permissions_modal_supports_standard_and_advanced_tool_overrides() {
    use crate::dashboard::DashboardAction;
    use meh_core::{PermissionDecision, PermissionMode, ToolPermissionOverride};
    let dir = tempdir().unwrap();
    let mut state = app(AppConfig::default());
    state.config_path = dir.path().join("config.toml");
    let mut term = terminal();

    submit(&mut state, "/permissions");
    assert_eq!(state.modal, ActiveModal::Permissions);
    // Select Auto Approve on Standard tab.
    key(&mut state, KeyCode::Down);
    // Right arrow switches to Advanced tab, and Left arrow switches cleanly back to Standard.
    key(&mut state, KeyCode::Right);
    assert_eq!(state.dashboard.permissions_tab, 1);
    key(&mut state, KeyCode::Left);
    assert_eq!(state.dashboard.permissions_tab, 0);
    key(&mut state, KeyCode::Right);
    let adv = text(draw(&mut term, &state));
    assert!(adv.contains("Base mode: Auto Approve"), "{adv}");
    assert!(adv.contains("shell"), "{adv}");

    // Navigate to `shell` (index 6), press Enter to enter edit mode, pick Allow, test Esc discard first.
    for _ in 0..6 {
        key(&mut state, KeyCode::Down);
    }
    key(&mut state, KeyCode::Enter);
    assert!(state.dashboard.permissions_editing_tool.is_some());
    key(&mut state, KeyCode::Right);
    let editing = text(draw(&mut term, &state));
    assert!(editing.contains("✎ shell"), "{editing}");
    key(&mut state, KeyCode::Esc);
    // Esc discards only the in-progress rule edit and stays in the Advanced tab.
    assert!(state.dashboard.permissions_editing_tool.is_none());
    assert_eq!(state.modal, ActiveModal::Permissions);
    assert_eq!(
        state.dashboard.permissions_draft.override_for_key("shell"),
        ToolPermissionOverride::Inherit
    );

    // Enter edit mode again, pick Allow, and confirm with Enter (persists immediately).
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Right);
    key(&mut state, KeyCode::Enter);
    assert!(state.dashboard.permissions_editing_tool.is_none());
    assert_eq!(state.modal, ActiveModal::Permissions);

    // Close modal with Esc.
    key(&mut state, KeyCode::Esc);
    assert_eq!(state.modal, ActiveModal::None);

    let effective = state.config.effective_permissions();
    assert_eq!(effective.mode, PermissionMode::AutoApprove);
    assert_eq!(
        effective.override_for_key("shell"),
        ToolPermissionOverride::Allow
    );
    assert_eq!(
        effective.decision_for_tool("shell"),
        Some(PermissionDecision::Allow)
    );
    assert_eq!(effective.display_badge(), "Auto Approve +1");
    assert!(matches!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::SetPermissionPolicy(p)) if p == effective
    ));
    let saved = AppConfig::load_from_path(&state.config_path).unwrap();
    assert_eq!(saved.effective_permissions(), effective);
}

#[test]
fn secret_prompt_masks_input_and_never_exposes_plaintext_in_ui_or_debug() {
    let mut state = app(AppConfig::default());
    let mut term = terminal();
    let (tx, rx) = std::sync::mpsc::channel();
    state.handle_event(TuiEvent::SecretRequest {
        name: "sudo_password".into(),
        prompt: "Install system package".into(),
        suggested_scope: SecretScope::Once,
        delivery: SecretDelivery::File,
        has_stored_persistent: false,
        reply: tx,
    });
    type_text(&mut state, "my-top-secret-pw");
    let rendered = text(draw(&mut term, &state));
    assert!(rendered.contains("sudo_password"), "{rendered}");
    assert!(
        rendered.contains("MEH_SECRET_FILE_SUDO_PASSWORD"),
        "{rendered}"
    );
    assert!(!rendered.contains("my-top-secret-pw"), "{rendered}");

    // Cycle scope Once -> Session and approve.
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Enter);
    let response = rx.recv().unwrap();
    assert!(!format!("{response:?}").contains("my-top-secret-pw"));
    match response {
        SecretPromptResponse::Provided {
            ref value,
            scope,
            delivery,
        } => {
            assert_eq!(value, "my-top-secret-pw");
            assert_eq!(scope, SecretScope::Session);
            assert_eq!(delivery, SecretDelivery::File);
        }
        other => panic!("expected Provided, got {other:?}"),
    }
}

#[test]
fn reload_command_dispatches_and_handles_reloaded_and_validation_events() {
    use crate::dashboard::DashboardAction;
    let mut state = provider_app();
    submit(&mut state, "/reload");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::ReloadConfig {
            validate_only: false
        }]
    );

    submit(&mut state, "/reload validate");
    submit(&mut state, "/reload-config VALIDATE");
    assert_eq!(
        queued(&mut state),
        vec![
            DashboardAction::ReloadConfig {
                validate_only: true
            },
            DashboardAction::ReloadConfig {
                validate_only: true
            }
        ]
    );

    let mut updated = state.config.clone();
    updated.keybindings.newline = "ctrl+enter".into();
    state.handle_event(TuiEvent::ConfigReloaded(updated));
    assert_eq!(state.config.keybindings.newline, "ctrl+enter");
    assert_eq!(
        state.active_toast().map(|t| t.title.as_str()),
        Some("Config reloaded")
    );

    state.handle_event(TuiEvent::ConfigValidationAlert(
        "Config invalid: unknown keybinding".into(),
    ));
    assert_eq!(state.config.keybindings.newline, "ctrl+enter");
    assert!(state
        .toast_queue
        .iter()
        .any(|t| t.title == "Config validation issue" && t.body.contains("unknown keybinding")));
}

#[test]
fn multiline_composer_supports_configurable_newlines_paste_history_and_readline() {
    let mut state = provider_app();
    let mut term = terminal();

    // Default Alt+Enter inserts a newline instead of submitting.
    type_text(&mut state, "line one");
    state.handle_key(KeyCode::Enter, KeyModifiers::ALT, VIEWPORT);
    type_text(&mut state, "line two");
    // Trailing backslash + Enter also inserts a newline.
    type_text(&mut state, "\\");
    key(&mut state, KeyCode::Enter);
    type_text(&mut state, "line three");
    assert_eq!(state.input, "line one\nline two\nline three");
    assert!(queued(&mut state).is_empty());

    // Composer expands to show multiline content.
    let rendered = text(draw(&mut term, &state));
    assert!(rendered.contains("line one"), "{rendered}");
    assert!(rendered.contains("line two"), "{rendered}");
    assert!(rendered.contains("line three"), "{rendered}");

    // Readline Ctrl+A / Ctrl+K / Ctrl+U / Ctrl+W edit within the current line.
    state.handle_key(KeyCode::Char('a'), KeyModifiers::CONTROL, VIEWPORT);
    state.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(state.input, "line one\nline two\n");
    type_text(&mut state, "alpha beta");
    state.handle_key(KeyCode::Char('w'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(state.input, "line one\nline two\nalpha ");
    state.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(state.input, "line one\nline two\n");

    // Configurable newline keybinding: ctrl+enter.
    state.config.keybindings.newline = "ctrl+enter".into();
    state.handle_key(KeyCode::Enter, KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(state.input, "line one\nline two\n\n");

    // Bracketed paste inserts multiline text without submitting.
    state.input.clear();
    state.input_cursor = 0;
    state.handle_paste("first\r\nsecond");
    assert_eq!(state.input, "first\nsecond");
    assert!(queued(&mut state).is_empty());

    // Submit records input_history and Up/Down navigates history at line boundaries.
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.input, "");
    assert_eq!(state.input_history, vec!["first\nsecond"]);
    state.handle_event(TuiEvent::TurnFinished { interrupted: false });

    type_text(&mut state, "draft");
    key(&mut state, KeyCode::Up);
    assert_eq!(state.input, "first\nsecond");
    // Cursor is at end of line 2; first Up moves to line 1 before browsing further history.
    key(&mut state, KeyCode::Up);
    assert_eq!(state.input, "first\nsecond");
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Down);
    assert_eq!(state.input, "draft");
}

#[test]
fn busy_agent_supports_queueing_steer_interrupt_activity_bar_and_smart_ctrl_c() {
    use crate::dashboard::DashboardAction;
    let mut state = provider_app();
    let mut term = terminal();

    // First prompt marks agent busy and emits Complete.
    submit(&mut state, "initial task");
    assert!(state.agent_busy);
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::Complete {
            provider_id: "local".into(),
            model_id: "test-model".into(),
            prompt: "initial task".into(),
        }]
    );

    // Live activity status renders in the animated activity bar with interrupt/steer hints.
    state.handle_event(TuiEvent::Activity("Running cargo test".into()));
    let busy_view = text(draw(&mut term, &state));
    assert!(busy_view.contains("Running cargo test"), "{busy_view}");
    assert!(busy_view.contains("Esc interrupt"), "{busy_view}");
    assert!(busy_view.contains("Ctrl+S steer"), "{busy_view}");

    // Submitting while busy queues the follow-up prompt instead of dispatching immediately.
    submit(&mut state, "queued follow-up");
    assert!(queued(&mut state).is_empty());
    assert_eq!(state.queued_prompts.len(), 1);

    // Smart Ctrl+C with non-empty input clears only the input.
    type_text(&mut state, "temporary text");
    state.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(state.input, "");
    assert!(!state.should_quit);
    assert!(state.agent_busy);

    // Steer shortcut (default Ctrl+S) interrupts current turn and immediately sends the new prompt.
    type_text(&mut state, "urgent correction");
    state.handle_key(KeyCode::Char('s'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(
        queued(&mut state),
        vec![
            DashboardAction::Interrupt,
            DashboardAction::Complete {
                provider_id: "local".into(),
                model_id: "test-model".into(),
                prompt: "urgent correction".into(),
            }
        ]
    );
    assert!(state.agent_busy);

    // TurnFinished (not interrupted) auto-dispatches the queued prompt.
    state.handle_event(TuiEvent::TurnFinished { interrupted: false });
    assert!(state.agent_busy);
    assert!(state.queued_prompts.is_empty());
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::Complete {
            provider_id: "local".into(),
            model_id: "test-model".into(),
            prompt: "queued follow-up".into(),
        }]
    );

    // Queue another prompt: the first Esc pulls it back into the composer without
    // interrupting, the next one interrupts and keeps the restored text.
    submit(&mut state, "restore me");
    key(&mut state, KeyCode::Esc);
    assert!(state.agent_busy);
    assert!(state.queued_prompts.is_empty());
    assert_eq!(state.input, "restore me");
    assert!(queued(&mut state).is_empty());
    key(&mut state, KeyCode::Esc);
    assert!(!state.agent_busy);
    assert_eq!(state.input, "restore me");
    assert_eq!(queued(&mut state), vec![DashboardAction::Interrupt]);

    // Idle with empty input: Ctrl+C exits cleanly.
    state.input.clear();
    state.input_cursor = 0;
    state.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL, VIEWPORT);
    assert!(state.should_quit);
}

// ---------------------------------------------------------------------------------------------
// `/config` (slash command, modal, argument autocomplete) and `/providers` edit/toggle/delete.
// Every test redirects `state.config_path` into its own tempdir, so ~/.meh is never touched.
// ---------------------------------------------------------------------------------------------

/// App whose global config file lives in `dir`, so nothing is written to the real `~/.meh`.
fn isolated_app(dir: &std::path::Path, config: AppConfig) -> AppState {
    let mut state = app(config);
    state.config_path = dir.join("config.toml");
    state
}

/// Types a command line and submits it. Esc first dismisses any completion popup, so Enter
/// sends the text as typed instead of accepting a suggestion.
fn run_command(state: &mut AppState, line: &str) {
    type_text(state, line);
    key(state, KeyCode::Esc);
    key(state, KeyCode::Enter);
}

/// Labels of the open completion popup, sorted. Empty when no popup is open.
fn completion_labels(state: &AppState) -> Vec<String> {
    let mut labels: Vec<String> = state
        .completion
        .popup
        .as_ref()
        .map(|popup| popup.suggestions.iter().map(|s| s.label.clone()).collect())
        .unwrap_or_default();
    labels.sort();
    labels
}

/// Moves the open `/config` modal with the arrow keys onto the tab and row holding `setting`.
fn select_config_row(state: &mut AppState, setting: &str) {
    let spec = meh_config::find_setting(setting).unwrap();
    let tab = meh_config::SettingCategory::ALL
        .iter()
        .position(|c| *c == spec.category)
        .unwrap();
    let row = meh_config::setting_specs()
        .iter()
        .filter(|s| s.category == spec.category)
        .position(|s| s.key == spec.key)
        .unwrap();
    for _ in 0..tab {
        key(state, KeyCode::Right);
    }
    for _ in 0..row {
        key(state, KeyCode::Down);
    }
}

fn backspaces(state: &mut AppState, count: usize) {
    for _ in 0..count {
        key(state, KeyCode::Backspace);
    }
}

fn is_apply_config(action: &DashboardAction) -> bool {
    matches!(action, DashboardAction::ApplyConfig(_))
}

fn provider_enabled_on_disk(path: &std::path::Path, id: &str) -> bool {
    AppConfig::load_from_path(path)
        .unwrap()
        .providers
        .iter()
        .find(|p| p.id == id)
        .unwrap()
        .enabled
}

/// Two saved providers: `alpha` (selected first) and `beta`, both enabled with a default model.
fn two_providers() -> AppConfig {
    let mut alpha = provider("alpha", true, Some("a-model"));
    alpha.display_name = "Alpha".into();
    alpha.base_url = Some("https://alpha.example/v1".into());
    let mut beta = provider("beta", true, Some("b-model"));
    beta.display_name = "Beta".into();
    beta.base_url = Some("https://beta.example/v1".into());
    AppConfig {
        providers: vec![alpha, beta],
        ..AppConfig::default()
    }
}

/// Writes `config` to the isolated file, then opens `/providers` the way a user does.
fn providers_modal(dir: &std::path::Path, config: AppConfig) -> AppState {
    let mut state = isolated_app(dir, config);
    state.config.save_to_path(&state.config_path).unwrap();
    run_command(&mut state, "/providers");
    assert_eq!(state.modal, ActiveModal::Providers);
    state
}

#[test]
fn config_aliases_open_the_modal_and_typed_text_stays_out_of_the_composer() {
    for command in ["/config", "/settings", "/cfg"] {
        let dir = tempdir().unwrap();
        let mut state = isolated_app(dir.path(), AppConfig::default());
        run_command(&mut state, command);
        assert_eq!(state.modal, ActiveModal::Config, "{command}");
        assert!(state.input.is_empty(), "{command}");

        type_text(&mut state, "abcxyz");
        assert!(
            state.input.is_empty(),
            "{command}: typed text reached the composer"
        );
        assert_eq!(state.modal, ActiveModal::Config, "{command}");
        assert!(!dir.path().join("config.toml").exists(), "{command}");

        key(&mut state, KeyCode::Esc);
        assert_eq!(state.modal, ActiveModal::None, "{command}");
    }
}

#[test]
fn config_set_get_reset_persist_one_key_and_report_errors_without_changes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = isolated_app(dir.path(), AppConfig::default());

    run_command(&mut state, "/config set keybindings.newline ctrl+j");
    assert_eq!(state.config.keybindings.newline, "ctrl+j");
    // The file holds only the one key. `toml` is not a dependency of this crate, so the check
    // compares the written text, which is the serialized single-key table.
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().trim(),
        "[keybindings]\nnewline = \"ctrl+j\""
    );
    assert!(queued(&mut state).iter().any(is_apply_config));

    run_command(&mut state, "/config get newline");
    assert!(
        last_system(&state).starts_with("keybindings.newline = ctrl+j"),
        "{}",
        last_system(&state)
    );

    run_command(&mut state, "/config reset keybindings.newline");
    assert_eq!(state.config.keybindings.newline, "alt+enter");
    assert!(
        last_system(&state).starts_with("keybindings.newline = alt+enter"),
        "{}",
        last_system(&state)
    );
    // Resetting the only key leaves a file with no content.
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "");
    assert!(queued(&mut state).iter().any(is_apply_config));

    // Rejected input leaves the config, the file and the action queue untouched.
    let config_before = format!("{:?}", state.config);
    let file_before = std::fs::read_to_string(&path).unwrap();
    run_command(&mut state, "/config set nope 1");
    assert_eq!(last_system(&state), "Unknown setting: nope");
    run_command(&mut state, "/config set heartbeat_interval_secs 0");
    assert!(
        last_system(&state).contains("expected integer 1..=300"),
        "{}",
        last_system(&state)
    );
    assert_eq!(format!("{:?}", state.config), config_before);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), file_before);
    assert!(queued(&mut state).is_empty());

    run_command(&mut state, "/config list");
    let listing = last_system(&state);
    assert_eq!(meh_config::setting_specs().len(), 30);
    assert_eq!(listing.lines().count(), 30, "{listing}");
    for spec in meh_config::setting_specs() {
        assert!(listing.contains(spec.key), "missing {}", spec.key);
    }

    run_command(&mut state, "/config validate");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::ReloadConfig {
            validate_only: true
        }]
    );
}

#[test]
fn config_modal_enum_escape_discards_while_enter_persists() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = isolated_app(dir.path(), AppConfig::default());
    run_command(&mut state, "/config");
    assert_eq!(state.modal, ActiveModal::Config);
    select_config_row(&mut state, "general.default_permission_mode");

    // Enter opens the editor, Right cycles the choice, Esc abandons it.
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Right);
    key(&mut state, KeyCode::Esc);
    assert_eq!(state.modal, ActiveModal::Config);
    assert_eq!(
        state
            .config
            .get_setting("general.default_permission_mode")
            .unwrap(),
        "ask"
    );
    assert!(!path.exists());
    assert!(queued(&mut state).is_empty());

    // Enter, Right, Enter saves the chosen value.
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Right);
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::Config);
    assert_eq!(
        state
            .config
            .get_setting("general.default_permission_mode")
            .unwrap(),
        "auto_approve"
    );
    assert_eq!(
        AppConfig::load_from_path(&path)
            .unwrap()
            .general
            .default_permission_mode,
        "auto_approve"
    );
    assert!(queued(&mut state).iter().any(is_apply_config));

    key(&mut state, KeyCode::Esc);
    assert_eq!(state.modal, ActiveModal::None);
}

#[test]
fn config_modal_integer_edit_rejects_out_of_range_and_keeps_editing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = isolated_app(dir.path(), AppConfig::default());
    run_command(&mut state, "/config");
    select_config_row(&mut state, "general.live_recovery_polling_secs");

    key(&mut state, KeyCode::Enter);
    let current = state
        .config
        .get_setting("general.live_recovery_polling_secs")
        .unwrap();
    backspaces(&mut state, current.len());
    type_text(&mut state, "9999");
    key(&mut state, KeyCode::Enter);

    // 9999 is outside 1..=3600: the error is shown and the editor stays open.
    let shown = text(draw(&mut terminal(), &state));
    assert!(shown.contains("expected integer 1..=3600"), "{shown}");
    assert!(shown.contains('✎'), "{shown}");
    assert_eq!(state.modal, ActiveModal::Config);
    assert_eq!(
        state
            .config
            .get_setting("general.live_recovery_polling_secs")
            .unwrap(),
        current
    );
    assert!(!path.exists());
    assert!(queued(&mut state).is_empty());

    // Correcting the buffer and pressing Enter persists the digits.
    backspaces(&mut state, "9999".len());
    type_text(&mut state, "60");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state
            .config
            .get_setting("general.live_recovery_polling_secs")
            .unwrap(),
        "60"
    );
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("live_recovery_polling_secs = 60"));
    assert_eq!(
        AppConfig::load_from_path(&path)
            .unwrap()
            .general
            .live_recovery_polling_secs,
        60
    );
    assert!(queued(&mut state).iter().any(is_apply_config));
}

#[test]
fn config_slash_arguments_autocomplete_verbs_keys_and_values() {
    fn labels_after(input: &str) -> Vec<String> {
        let dir = tempdir().unwrap();
        let mut state = isolated_app(dir.path(), AppConfig::default());
        type_text(&mut state, input);
        completion_labels(&state)
    }

    assert_eq!(
        labels_after("/config "),
        ["get", "list", "reset", "set", "validate"]
    );

    let keys = labels_after("/config set keyb");
    assert!(
        keys.contains(&"keybindings.newline".to_string()),
        "{keys:?}"
    );
    assert!(
        keys.contains(&"keybindings.steer_send".to_string()),
        "{keys:?}"
    );

    assert_eq!(
        labels_after("/config set keybindings.newline "),
        ["alt+enter", "ctrl+enter", "ctrl+j", "shift+enter"]
    );
    assert_eq!(
        labels_after("/config set general.startup_usage_check "),
        ["false", "true"]
    );
}

#[test]
fn providers_t_toggles_enabled_on_disk_and_queues_apply() {
    let dir = tempdir().unwrap();
    let mut state = providers_modal(dir.path(), two_providers());

    key(&mut state, KeyCode::Char('t'));
    assert!(!provider_enabled_on_disk(&state.config_path, "alpha"));
    assert!(provider_enabled_on_disk(&state.config_path, "beta"));
    assert!(!state.config.providers[0].enabled);
    assert!(state.dashboard.providers_error.is_none());
    assert!(queued(&mut state).iter().any(is_apply_config));

    key(&mut state, KeyCode::Char('t'));
    assert!(provider_enabled_on_disk(&state.config_path, "alpha"));
    assert!(state.config.providers[0].enabled);
    assert!(queued(&mut state).iter().any(is_apply_config));
}

#[test]
fn providers_e_edits_fields_with_typed_letters_and_enter_saves_blank_optionals() {
    let dir = tempdir().unwrap();
    let mut state = providers_modal(dir.path(), two_providers());

    key(&mut state, KeyCode::Char('e'));
    let form = state
        .dashboard
        .provider_edit_form
        .clone()
        .expect("edit form");
    assert_eq!((form.id.as_str(), form.field), ("alpha", 0));

    // h, l, t and d are text inside the form, not navigation keys.
    backspaces(&mut state, form.display_name.len() + 2);
    type_text(&mut state, "New hltd");
    key(&mut state, KeyCode::Tab);
    assert_eq!(
        state.dashboard.provider_edit_form.as_ref().unwrap().field,
        1
    );
    backspaces(&mut state, form.base_url.len() + 2);
    assert_eq!(
        state
            .dashboard
            .provider_edit_form
            .as_ref()
            .unwrap()
            .display_name,
        "New hltd"
    );
    key(&mut state, KeyCode::Enter);

    assert!(state.dashboard.provider_edit_form.is_none());
    assert!(state.dashboard.providers_error.is_none());
    let saved = AppConfig::load_from_path(&state.config_path).unwrap();
    let alpha = saved.providers.iter().find(|p| p.id == "alpha").unwrap();
    assert_eq!(alpha.display_name, "New hltd");
    assert_eq!(alpha.base_url, None);
    assert_eq!(alpha.default_model.as_deref(), Some("a-model"));
    assert_eq!(state.config.providers[0].display_name, "New hltd");
    assert_eq!(state.config.providers[0].base_url, None);
    assert!(queued(&mut state).iter().any(is_apply_config));
}

#[test]
fn providers_e_esc_discards_typed_edits_without_touching_disk() {
    let dir = tempdir().unwrap();
    let mut state = providers_modal(dir.path(), two_providers());
    let file_before = std::fs::read(&state.config_path).unwrap();

    key(&mut state, KeyCode::Char('e'));
    type_text(&mut state, "zzz");
    assert_eq!(
        state
            .dashboard
            .provider_edit_form
            .as_ref()
            .unwrap()
            .display_name,
        "Alphazzz"
    );
    key(&mut state, KeyCode::Esc);

    assert!(state.dashboard.provider_edit_form.is_none());
    assert_eq!(state.modal, ActiveModal::Providers);
    assert_eq!(state.config.providers[0].display_name, "Alpha");
    assert_eq!(std::fs::read(&state.config_path).unwrap(), file_before);
    assert!(queued(&mut state).is_empty());
}

#[test]
fn providers_e_invalid_base_url_keeps_form_open_with_error_and_file_unchanged() {
    let dir = tempdir().unwrap();
    let mut state = providers_modal(dir.path(), two_providers());
    let file_before = std::fs::read(&state.config_path).unwrap();

    key(&mut state, KeyCode::Char('e'));
    key(&mut state, KeyCode::Tab);
    backspaces(&mut state, "https://alpha.example/v1".len() + 2);
    type_text(&mut state, "ftp://x");
    key(&mut state, KeyCode::Enter);

    let form = state
        .dashboard
        .provider_edit_form
        .as_ref()
        .expect("form stays open after a rejected save");
    assert_eq!(form.base_url, "ftp://x");
    let error = state.dashboard.providers_error.as_deref().unwrap_or("");
    assert!(error.contains("Invalid base_url"), "{error}");
    assert_eq!(std::fs::read(&state.config_path).unwrap(), file_before);
    assert_eq!(
        state.config.providers[0].base_url.as_deref(),
        Some("https://alpha.example/v1")
    );
    assert!(queued(&mut state).is_empty());

    key(&mut state, KeyCode::Esc);
    assert!(state.dashboard.provider_edit_form.is_none());
    assert_eq!(state.modal, ActiveModal::Providers);
}

#[test]
fn providers_d_then_esc_cancels_and_d_again_removes_provider_and_its_defaults() {
    let dir = tempdir().unwrap();
    let mut config = two_providers();
    config.general.default_provider = Some("beta".into());
    config.general.default_model = Some("beta:b-model".into());
    let mut state = providers_modal(dir.path(), config);

    key(&mut state, KeyCode::Char('d'));
    assert!(state.dashboard.confirm_delete_provider);
    key(&mut state, KeyCode::Esc);
    assert!(!state.dashboard.confirm_delete_provider);
    assert_eq!(
        AppConfig::load_from_path(&state.config_path)
            .unwrap()
            .providers
            .len(),
        2
    );
    assert!(queued(&mut state).is_empty());

    key(&mut state, KeyCode::Down);
    assert_eq!(state.dashboard.selected_provider, 1);
    key(&mut state, KeyCode::Char('d'));
    key(&mut state, KeyCode::Char('d'));

    let ids = |config: &AppConfig| {
        config
            .providers
            .iter()
            .map(|p| p.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&state.config), ["alpha"]);
    assert_eq!(state.config.general.default_provider, None);
    assert_eq!(state.config.general.default_model, None);
    // The selection was on the removed row, so it moves back onto the remaining provider.
    assert_eq!(state.dashboard.selected_provider, 0);

    let saved = AppConfig::load_from_path(&state.config_path).unwrap();
    assert_eq!(ids(&saved), ["alpha"]);
    assert_eq!(saved.general.default_provider, None);
    assert_eq!(saved.general.default_model, None);
    assert!(queued(&mut state).iter().any(is_apply_config));
    assert_eq!(last_system(&state), "Provider beta deleted.");
}

#[test]
fn providers_arrows_and_tab_switch_panes_when_models_exist_and_a_opens_login() {
    let dir = tempdir().unwrap();
    let mut state = providers_modal(dir.path(), two_providers());
    // `alpha` has a default model, so its model pane is populated.
    let focus = |state: &AppState| state.dashboard.providers_focus_models;

    key(&mut state, KeyCode::Right);
    assert!(focus(&state));
    key(&mut state, KeyCode::Left);
    assert!(!focus(&state));
    key(&mut state, KeyCode::Tab);
    assert!(focus(&state));
    key(&mut state, KeyCode::Tab);
    assert!(!focus(&state));
    key(&mut state, KeyCode::Right);
    assert!(focus(&state));
    key(&mut state, KeyCode::Left);
    assert!(!focus(&state));

    key(&mut state, KeyCode::Char('a'));
    assert_eq!(state.modal, ActiveModal::Login);
}

#[test]
fn config_modal_commits_fallback_order_typed_as_a_comma_separated_list() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = isolated_app(dir.path(), AppConfig::default());
    run_command(&mut state, "/config");
    assert_eq!(state.modal, ActiveModal::Config);
    select_config_row(&mut state, "web_search.fallback_order");

    key(&mut state, KeyCode::Enter);
    // The editor opens pre-filled with the current list, so clear it before typing.
    let current = state
        .config
        .get_setting("web_search.fallback_order")
        .unwrap();
    backspaces(&mut state, current.len());
    type_text(&mut state, "tavily,exa");
    key(&mut state, KeyCode::Enter);

    assert_eq!(state.config.web_search.fallback_order, ["tavily", "exa"]);
    assert_eq!(state.modal, ActiveModal::Config);
    assert!(queued(&mut state).iter().any(is_apply_config));
    assert_eq!(
        AppConfig::load_from_path(&path)
            .unwrap()
            .web_search
            .fallback_order,
        ["tavily", "exa"]
    );
}

#[test]
fn config_modal_rejects_an_invalid_fallback_order_and_keeps_editing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = isolated_app(dir.path(), AppConfig::default());
    run_command(&mut state, "/config");
    select_config_row(&mut state, "web_search.fallback_order");

    key(&mut state, KeyCode::Enter);
    let current = state
        .config
        .get_setting("web_search.fallback_order")
        .unwrap();
    backspaces(&mut state, current.len());
    type_text(&mut state, "tavily,,exa");
    key(&mut state, KeyCode::Enter);

    let shown = text(draw(&mut terminal(), &state));
    assert!(shown.contains("unknown or empty backend"), "{shown}");
    assert!(shown.contains('✎'), "{shown}");
    assert_eq!(state.modal, ActiveModal::Config);
    assert_eq!(
        state
            .config
            .get_setting("web_search.fallback_order")
            .unwrap(),
        current
    );
    assert!(!path.exists());
    assert!(queued(&mut state).is_empty());
}

#[test]
fn background_commands_dispatch_and_reject_invalid_arguments() {
    let mut state = app(AppConfig::default());
    for (input, expected) in [
        ("/agents list", DashboardAction::ShowAgents),
        (
            "/agents cancel sa-1",
            DashboardAction::CancelSubagent { id: "sa-1".into() },
        ),
        (
            "/shells run echo hi",
            DashboardAction::RunShell {
                command: "echo hi".into(),
            },
        ),
        (
            "/shells input sh-1 hello there",
            DashboardAction::ShellInput {
                id: "sh-1".into(),
                input: "hello there".into(),
            },
        ),
        (
            "/shells kill sh-1",
            DashboardAction::KillShell { id: "sh-1".into() },
        ),
    ] {
        submit(&mut state, input);
        assert_eq!(queued(&mut state), vec![expected], "{input}");
    }
    for input in [
        "/agents cancel",
        "/shells input sh-1",
        "/shells kill sh-1 extra",
    ] {
        submit(&mut state, input);
        assert!(last_system(&state).starts_with("Usage:"));
        assert!(queued(&mut state).is_empty());
    }
}

#[test]
fn update_and_upgrade_commands_enforce_two_step_confirmation() {
    let mut state = app(AppConfig::default());

    // Bare `/update` and `/upgrade` default to safe check-only mode.
    submit(&mut state, "/update");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SelfUpdate(commands::UpdateCommand {
            check_only: true,
            confirm_pending: false,
            confirmed: false,
            nightly: false,
            version: None,
            from_source: false,
            with_rustxng: false,
        })]
    );
    submit(&mut state, "/upgrade check");
    assert_eq!(queued(&mut state).len(), 1);

    // `/update apply` stages a pending update without emitting an action yet.
    submit(&mut state, "/update apply");
    assert!(queued(&mut state).is_empty());
    assert!(last_system(&state).contains("/update confirm"));

    // `/update confirm` dispatches the staged update.
    submit(&mut state, "/update confirm");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SelfUpdate(commands::UpdateCommand {
            check_only: false,
            confirm_pending: false,
            confirmed: true,
            nightly: false,
            version: None,
            from_source: false,
            with_rustxng: false,
        })]
    );

    // Confirming again with nothing pending produces an error.
    submit(&mut state, "/update confirm");
    assert!(queued(&mut state).is_empty());
    assert!(matches!(
        state.timeline.last(),
        Some(TimelineEntry::Error(_))
    ));

    // `/upgrade nightly --yes --with-rustxng` dispatches immediately.
    submit(&mut state, "/upgrade nightly --yes --with-rustxng");
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SelfUpdate(commands::UpdateCommand {
            check_only: false,
            confirm_pending: false,
            confirmed: true,
            nightly: true,
            version: None,
            from_source: false,
            with_rustxng: true,
        })]
    );
}

#[test]
fn effort_slash_command_sets_persists_and_rejects_invalid_values() {
    let dir = tempdir().unwrap();
    let mut state = app(AppConfig::default());
    state.config_path = dir.path().join("config.toml");

    submit(&mut state, "/effort");
    assert!(last_system(&state).contains("Reasoning effort: Auto"));
    assert!(queued(&mut state).is_empty());

    submit(&mut state, "/thinking high");
    assert_eq!(
        state.config.general.reasoning_effort,
        meh_core::ReasoningEffort::High
    );
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SetEffort(meh_core::ReasoningEffort::High)]
    );
    let saved = AppConfig::load_from_path(&state.config_path).unwrap();
    assert_eq!(
        saved.general.reasoning_effort,
        meh_core::ReasoningEffort::High
    );

    submit(&mut state, "/effort xhigh");
    assert_eq!(
        state.config.general.reasoning_effort,
        meh_core::ReasoningEffort::Max
    );
    assert_eq!(
        queued(&mut state),
        vec![DashboardAction::SetEffort(meh_core::ReasoningEffort::Max)]
    );

    submit(&mut state, "/effort bogus");
    assert!(queued(&mut state).is_empty());
    assert!(matches!(
        state.timeline.last(),
        Some(TimelineEntry::Error(_))
    ));
}

#[test]
fn copy_code_uses_injected_clipboard() {
    fn copy(text: &str) -> clipboard::CopyOutcome {
        assert_eq!(text, "hello");
        clipboard::CopyOutcome {
            native_tool: None,
            osc52: true,
            bytes: text.len(),
            lines: 1,
            error: None,
        }
    }
    let mut state = app(AppConfig::default());
    state.clipboard_copy = copy;
    state
        .timeline
        .push(TimelineEntry::Assistant("```text\nhello\n```".into()));
    state.input = "/copy code".into();
    state.submit_input();
    assert!(
        matches!(state.timeline.last(), Some(TimelineEntry::System(s)) if s.contains("Copied"))
    );
}

#[test]
fn ctrl_t_changes_and_persists_effort() {
    let mut state = app(AppConfig::default());
    state.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL, VIEWPORT);
    assert_eq!(
        state.config.general.reasoning_effort,
        meh_core::ReasoningEffort::Low
    );
    assert!(matches!(
        state.dashboard.actions.back(),
        Some(DashboardAction::SetEffort(meh_core::ReasoningEffort::Low))
    ));
    assert!(state.config_path.exists());
    let _ = std::fs::remove_file(&state.config_path);
}

#[test]
fn login_modal_shows_local_cli_badges_and_opencode_form_has_no_secret_field() {
    use crate::cli_detect::CliAvailability;
    let mut state = app(AppConfig::default());
    state.modal = ActiveModal::Login;
    state.dashboard.cli_availability = Some(CliAvailability {
        claude: true,
        codex: false,
        opencode: true,
    });
    let rendered = text(draw(&mut terminal(), &state));
    assert!(rendered.contains("Local CLIs:"), "{rendered}");
    assert!(rendered.contains("claude ✓"), "{rendered}");
    assert!(rendered.contains("codex ✗"), "{rendered}");
    assert!(rendered.contains("opencode ✓"), "{rendered}");
    assert!(rendered.contains("OpenCode CLI"), "{rendered}");

    for _ in 0..9 {
        key(&mut state, KeyCode::Down);
    }
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.login_form.as_ref().map(|f| f.template),
        Some(9)
    );
    let form = text(draw(&mut terminal(), &state));
    assert!(form.contains("Base URL (optional)"), "{form}");
    assert!(!form.contains("API key"), "{form}");
}

#[test]
fn opening_login_detects_local_clis_once_on_open() {
    let mut state = app(AppConfig::default());
    assert!(state.dashboard.cli_availability.is_none());
    state.input = "/login".into();
    state.submit_input();
    assert_eq!(state.modal, ActiveModal::Login);
    assert!(state.dashboard.cli_availability.is_some());
}

#[test]
fn status_command_and_aliases_queue_show_status_without_a_modal() {
    for input in ["/status", "/cost", "/info"] {
        let mut state = app(AppConfig::default());
        submit(&mut state, input);
        assert_eq!(
            queued(&mut state),
            vec![DashboardAction::ShowStatus],
            "{input}"
        );
        assert_eq!(state.modal, ActiveModal::None, "{input}");
    }

    let mut state = app(AppConfig::default());
    submit(&mut state, "/status now");
    assert!(last_system(&state).starts_with("Usage: /status"));
    assert!(queued(&mut state).is_empty());
}

#[test]
fn welcome_points_to_login_until_a_provider_exists() {
    let mut state = app(AppConfig::default());
    let screen = text(draw(&mut terminal(), &state));
    assert!(screen.contains("No provider yet: run /login"), "{screen}");
    state.config.providers.push(ProviderConfig {
        id: "p".into(),
        display_name: "Provider".into(),
        kind: ProviderKind::OpenAiCompat,
        enabled: true,
        base_url: None,
        default_model: None,
        command: None,
        args: vec![],
        auth_method: AuthMethod::ApiKey,
        reset_ticket_supported: false,
    });
    assert!(!text(draw(&mut terminal(), &state)).contains("No provider yet"));
}
