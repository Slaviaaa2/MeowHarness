//! Main conversation layout: header, welcome state, docked approval card, queue strip,
//! composer, status bar, and the keys that act on them.
use super::*;
use crate::dashboard::DashboardAction;
use meh_core::{
    BorderStyle, HeaderStyle, PermissionDecision, PermissionMode, ProviderConfig, ProviderKind,
};
use ratatui::{
    backend::{Backend, TestBackend},
    layout::Position,
};
use std::sync::mpsc::{channel, Receiver};

const SIZES: [(u16, u16); 2] = [(80, 24), (120, 40)];

fn app() -> AppState {
    let mut state = AppState::new(AppConfig::default());
    state.light_terminal = false;
    state
}

fn render(state: &AppState, (width, height): (u16, u16)) -> (Vec<String>, Position) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, state)).unwrap();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    let rows = terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect();
    (rows, cursor)
}

fn screen(state: &AppState, size: (u16, u16)) -> String {
    render(state, size).0.join("\n")
}

fn row_of(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is missing from:\n{}", rows.join("\n")))
}

fn press(state: &mut AppState, code: KeyCode, modifiers: KeyModifiers) {
    state.handle_key(code, modifiers, Rect::new(0, 0, 80, 24));
}

fn key(state: &mut AppState, code: KeyCode) {
    press(state, code, KeyModifiers::NONE);
}

fn request(state: &mut AppState, name: &str, arguments: &str) -> Receiver<bool> {
    let (reply, answer) = channel();
    state.handle_event(TuiEvent::ToolApproval {
        name: name.into(),
        arguments: arguments.into(),
        reply,
    });
    answer
}

const CARGO_TEST: &str = r#"{"command":"cargo test"}"#;

#[test]
fn approval_card_docks_between_timeline_and_composer() {
    for size in SIZES {
        let mut state = app();
        state
            .timeline
            .push(TimelineEntry::System("earlier timeline text".into()));
        let _answer = request(&mut state, "shell", CARGO_TEST);
        let (rows, _) = render(&state, size);
        let earlier = row_of(&rows, "earlier timeline text");
        let title = row_of(&rows, "⚠ Allow Shell?");
        let command = row_of(&rows, "$ cargo test");
        let allow = row_of(&rows, "Yes, allow once");
        let session = row_of(&rows, "Yes, allow shell for this session");
        let deny = row_of(&rows, "No, deny (Esc)");
        let composer = row_of(&rows, " Composer ");
        assert!(earlier < title && title < command && command < allow);
        assert!(allow < session && session < deny && deny < composer);
    }
}

#[test]
fn approval_selection_moves_and_enter_denies() {
    let mut state = app();
    let answer = request(&mut state, "shell", CARGO_TEST);
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Down);
    assert!(screen(&state, SIZES[0]).contains("❯ 3. No, deny"));
    key(&mut state, KeyCode::Enter);
    assert!(!answer.recv().unwrap());
    assert!(!screen(&state, SIZES[0]).contains("Allow Shell?"));
}

#[test]
fn session_allow_updates_runtime_only_and_auto_approves_later_requests() {
    let mut state = app();
    let permissions = format!("{:?}", state.config.permissions);
    let answer = request(&mut state, "shell", CARGO_TEST);
    key(&mut state, KeyCode::Char('2'));
    assert!(answer.recv().unwrap());
    let policy = state
        .dashboard
        .actions
        .iter()
        .find_map(|action| match action {
            DashboardAction::SetPermissionPolicy(policy) => Some(policy.clone()),
            _ => None,
        })
        .expect("session allow pushes the policy");
    assert_eq!(
        policy.decision_for_tool("shell"),
        Some(PermissionDecision::Allow)
    );
    assert_eq!(format!("{:?}", state.config.permissions), permissions);

    let answer = request(&mut state, "shell", CARGO_TEST);
    assert!(answer.try_recv().unwrap());
    assert!(!screen(&state, SIZES[0]).contains("Allow Shell?"));
}

#[test]
fn edit_and_write_previews_show_diff_and_content() {
    let old: Vec<String> = (0..10).map(|i| format!("old{i}")).collect();
    let arguments = serde_json::json!({
        "path": "src/lib.rs",
        "old": old.join("\n"),
        "new": "fresh line",
    })
    .to_string();
    let mut state = app();
    let _answer = request(&mut state, "edit_file", &arguments);
    let display = screen(&state, (120, 60));
    for expected in [
        "Allow Edit?",
        "src/lib.rs",
        "- old0",
        "- old7",
        "… 2 more lines",
        "+ fresh line",
    ] {
        assert!(display.contains(expected), "{expected:?}:\n{display}");
    }
    assert!(!display.contains("- old8"), "{display}");

    let mut state = app();
    let _answer = request(
        &mut state,
        "write_file",
        r#"{"path":"notes.txt","content":"alpha\nbeta"}"#,
    );
    let display = screen(&state, (120, 40));
    for expected in ["Allow Write?", "notes.txt", "2 lines", "alpha", "beta"] {
        assert!(display.contains(expected), "{expected:?}:\n{display}");
    }
}

#[test]
fn other_previews_list_arguments_and_unparsable_input_stays_raw() {
    let mut state = app();
    let _answer = request(&mut state, "web_search", r#"{"query":"rust","limit":3}"#);
    let display = screen(&state, SIZES[1]);
    assert!(display.contains("Allow web_search?"), "{display}");
    assert!(display.contains("query: rust"), "{display}");
    assert!(display.contains("limit: 3"), "{display}");

    let mut state = app();
    let _answer = request(&mut state, "shell", "not\u{1b} json");
    assert!(screen(&state, SIZES[0]).contains("not json"));
}

#[test]
fn long_preview_is_capped_and_scrolls() {
    let command: Vec<String> = (0..30).map(|i| format!("echo step{i}")).collect();
    let arguments = serde_json::json!({ "command": command.join("\n") }).to_string();
    let mut state = app();
    let _answer = request(&mut state, "shell", &arguments);
    let (rows, _) = render(&state, SIZES[0]);
    // 45% of 24 rows.
    assert_eq!(
        row_of(&rows, "PgUp/PgDn scroll") - row_of(&rows, "Allow Shell?") + 1,
        10
    );
    assert!(!rows.join("\n").contains("echo step8"));
    // Small steps: each PgDn moves two rows, so no row is skipped in a 5-row preview.
    key(&mut state, KeyCode::PageDown);
    let display = screen(&state, SIZES[0]);
    assert!(display.contains("echo step2"), "{display}");
    assert!(!display.contains("echo step8"), "{display}");
    for _ in 0..2 {
        key(&mut state, KeyCode::PageDown);
    }
    assert!(screen(&state, SIZES[0]).contains("echo step8"));
    for _ in 0..20 {
        key(&mut state, KeyCode::PageDown);
    }
    let display = screen(&state, SIZES[0]);
    assert!(display.contains("echo step29"), "{display}");
    assert!(display.contains("Yes, allow once"), "{display}");
    // The stored offset is capped at the end, so one PgUp immediately moves the preview back.
    key(&mut state, KeyCode::PageUp);
    let display = screen(&state, SIZES[0]);
    assert!(!display.contains("echo step29"), "{display}");
    assert!(display.contains("echo step27"), "{display}");
}

#[test]
fn welcome_state_disappears_after_the_first_entry() {
    for size in SIZES {
        let mut state = app();
        let display = screen(&state, size);
        for expected in ["✻ Welcome to Meow Harness", "cwd: ", "mode: ", "/help"] {
            assert!(display.contains(expected), "{expected:?}:\n{display}");
        }
        state.timeline.push(TimelineEntry::User("hello".into()));
        assert!(!screen(&state, size).contains("Welcome to Meow Harness"));
    }
}

#[test]
fn header_style_changes_timeline_height_and_content() {
    for (width, height) in SIZES {
        let viewport = Rect::new(0, 0, width, height);
        let mut state = app();
        let mut timeline_height = |style| {
            state.config.theme.header_style = style;
            view::timeline_area(viewport, &state).height
        };
        let hidden = timeline_height(HeaderStyle::Hidden);
        let minimal = timeline_height(HeaderStyle::Minimal);
        let full = timeline_height(HeaderStyle::Full);
        assert_eq!(hidden, minimal + 1);
        assert_eq!(minimal, full + 1);
    }

    let mut state = app();
    state.working_directory = PathBuf::from("/srv/some-project");
    state.timeline.push(TimelineEntry::User("hello".into()));
    let (rows, _) = render(&state, SIZES[0]);
    assert!(rows[0].contains("Meow Harness"));
    assert!(
        rows[0].trim_end().ends_with("/srv/some-project"),
        "{}",
        rows[0]
    );
    state.config.theme.header_style = HeaderStyle::Hidden;
    assert!(!screen(&state, SIZES[0]).contains("Meow Harness"));
}

#[test]
fn header_abbreviates_the_home_directory() {
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
        return;
    };
    let mut state = app();
    state.working_directory = PathBuf::from(home).join("project");
    state.timeline.push(TimelineEntry::User("hello".into()));
    let (rows, _) = render(&state, SIZES[1]);
    assert!(rows[0].trim_end().ends_with("~/project"), "{}", rows[0]);
}

#[test]
fn queued_prompts_show_a_strip_above_the_composer() {
    for size in SIZES {
        let mut state = app();
        state.agent_busy = true;
        state.queued_prompts.push_back("first follow-up".into());
        state.queued_prompts.push_back("second".into());
        let (rows, _) = render(&state, size);
        let strip = row_of(&rows, "↳ Queued (2): first follow-up · Esc edits");
        assert_eq!(strip + 1, row_of(&rows, " Composer "));
        assert_eq!(rows.join("\n").matches("Queued").count(), 1);
    }
}

#[test]
fn custom_prompt_symbol_is_rendered_and_offsets_the_cursor() {
    let mut state = app();
    state.config.theme.prompt_symbol = "λ>".into();
    let (rows, cursor) = render(&state, SIZES[0]);
    let row = row_of(&rows, "λ> Type a message");
    // Left border + "λ> ".
    assert_eq!(cursor, Position::new(4, row as u16));

    for ch in "ab".chars() {
        key(&mut state, KeyCode::Char(ch));
    }
    let (rows, cursor) = render(&state, SIZES[0]);
    let row = row_of(&rows, "λ> ab");
    assert_eq!(cursor, Position::new(6, row as u16));
}

#[test]
fn status_bar_hints_and_tokens_follow_theme_settings() {
    let mut state = app();
    state.dashboard.history.total_tokens.input_tokens = 12_300;
    state.config.theme.show_footer_hints = true;
    state.config.theme.show_token_bar = true;
    let (rows, _) = render(&state, (160, 40));
    let status = rows.last().unwrap();
    for expected in [
        "Latest",
        "tokens: 12.3k total",
        "shift+tab mode · ctrl+o tools · ctrl+t effort · pgup/pgdn scroll · Alt+Enter newline · /help",
    ] {
        assert!(status.contains(expected), "{expected:?}: {status}");
    }
    // Narrow terminals truncate the hints instead of overlapping the left side.
    let (rows, _) = render(&state, SIZES[0]);
    assert!(rows.last().unwrap().contains("Latest"));
    assert!(rows.last().unwrap().trim_end().ends_with('…'));
    assert!(!rows.last().unwrap().contains("ctrl+t effort"));

    state.config.theme.show_footer_hints = false;
    state.config.theme.show_token_bar = false;
    let (rows, _) = render(&state, (160, 40));
    let status = rows.last().unwrap();
    assert!(status.contains("Latest"), "{status}");
    assert!(!status.contains("shift+tab"), "{status}");
    assert!(!status.contains("tokens"), "{status}");
}

#[test]
fn border_style_applies_to_composer_card_and_popups() {
    let mut state = app();
    state.config.theme.border_style = BorderStyle::Double;
    state.timeline.push(TimelineEntry::User("hello".into()));
    let (rows, _) = render(&state, SIZES[0]);
    assert!(rows[row_of(&rows, " Composer ")].starts_with('╔'));
    let _answer = request(&mut state, "shell", CARGO_TEST);
    let (rows, _) = render(&state, SIZES[0]);
    assert!(rows[row_of(&rows, "Allow Shell?")].starts_with('╔'));
    key(&mut state, KeyCode::Esc);
    state.modal = ActiveModal::Help;
    let (rows, _) = render(&state, SIZES[0]);
    assert!(rows.iter().any(|row| row.contains("╔ ")), "{rows:#?}");

    state.modal = ActiveModal::None;
    state.config.theme.border_style = BorderStyle::Minimal;
    let (rows, cursor) = render(&state, SIZES[0]);
    let title = row_of(&rows, " Composer ");
    assert!(rows[title].starts_with(" Composer ─"), "{}", rows[title]);
    // Top border only: the input row is directly above the status bar.
    assert_eq!(cursor, Position::new(2, title as u16 + 1));
    assert_eq!(title + 3, rows.len());
}

#[test]
fn toast_stays_visible_over_a_modal_with_a_short_header() {
    for header in [HeaderStyle::Full, HeaderStyle::Hidden] {
        let mut state = app();
        state.config.theme.header_style = header;
        state.modal = ActiveModal::Help;
        state.notify(ToastNotification {
            title: "Reset Occurred!".into(),
            body: "quota is back".into(),
        });
        let display = screen(&state, SIZES[0]);
        assert!(display.contains("Reset Occurred!"), "{display}");
    }
}

#[test]
fn shift_tab_cycles_permission_modes() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = app();
    state.config_path = dir.path().join("config.toml");
    state.config.providers.push(ProviderConfig {
        id: "local".into(),
        display_name: "local".into(),
        kind: ProviderKind::OpenAiCompat,
        enabled: true,
        base_url: None,
        default_model: Some("test-model".into()),
        command: None,
        args: vec![],
        auth_method: meh_core::AuthMethod::ApiKey,
        reset_ticket_supported: false,
    });
    assert_eq!(
        state.config.effective_permissions().mode,
        PermissionMode::Ask
    );
    for expected in [
        PermissionMode::AutoApprove,
        PermissionMode::FullAccess,
        PermissionMode::Ask,
    ] {
        state.dashboard.actions.clear();
        press(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(state.config.effective_permissions().mode, expected);
        assert!(matches!(
            state.dashboard.actions.back(),
            Some(DashboardAction::SetPermissionPolicy(policy)) if policy.mode == expected
        ));
    }
}

#[test]
fn alt_arrows_scroll_the_timeline_by_three_rows() {
    let mut state = app();
    state.timeline = (0..60)
        .map(|i| TimelineEntry::System(format!("notice {i}")))
        .collect();
    press(&mut state, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(state.scroll_offset, 3);
    assert!(screen(&state, SIZES[0]).contains("↑ 3 rows"));
    press(&mut state, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(state.scroll_offset, 6);
    press(&mut state, KeyCode::Down, KeyModifiers::ALT);
    assert_eq!(state.scroll_offset, 3);
}

#[test]
fn status_bar_shows_effort_tools_and_git_branch_when_set() {
    let mut state = app();
    state.config.general.reasoning_effort = meh_core::ReasoningEffort::High;
    state.config.general.cli_tool_mode = meh_core::CliToolMode::Hybrid;
    state.git_branch = Some("main".into());
    // The wide terminal leaves room for the `ctrl+t effort` hint as well.
    let (rows, _) = render(&state, (200, 40));
    let status = rows.last().unwrap();
    for expected in ["effort:high", "tools:hybrid", "⎇ main", "ctrl+t effort"] {
        assert!(status.contains(expected), "{expected:?}: {status}");
    }
    // At 160 columns the hint is the first thing dropped, while the state segments stay.
    let (rows, _) = render(&state, (160, 40));
    let status = rows.last().unwrap();
    assert!(status.contains("effort:high"), "{status}");
    assert!(!status.contains("ctrl+t effort"), "{status}");

    // Auto effort and the native tool mode are the defaults, so neither is shown.
    state.config.general.reasoning_effort = meh_core::ReasoningEffort::Auto;
    state.config.general.cli_tool_mode = meh_core::CliToolMode::Native;
    state.git_branch = None;
    let (rows, _) = render(&state, (160, 40));
    let status = rows.last().unwrap();
    assert!(!status.contains("effort:"), "{status}");
    assert!(!status.contains("tools:"), "{status}");
    assert!(!status.contains('⎇'), "{status}");
}

#[test]
fn status_bar_branch_refresh_is_skipped_in_tests() {
    let mut state = app();
    let now = Instant::now();
    // Test builds never read the filesystem, so the cache stays unset.
    assert!(!state.refresh_git_branch(now));
    assert_eq!(state.git_branch, None);
    assert_eq!(state.git_branch_checked_at, None);
}
