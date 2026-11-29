//! `/usage` modal regressions: every provider stays visible, live countdowns, scrolling.
use super::*;
use crate::dashboard::UsageMeta;
use meh_core::{
    AuthMethod, ProviderConfig, ProviderKind, QuotaWindow, QuotaWindowKind, UsageSnapshot,
};
use ratatui::{backend::TestBackend, buffer::Cell, Terminal};

fn provider(id: &str, kind: ProviderKind) -> ProviderConfig {
    ProviderConfig {
        id: id.into(),
        display_name: id.into(),
        kind,
        enabled: true,
        base_url: None,
        default_model: None,
        command: None,
        args: vec![],
        auth_method: AuthMethod::CliSession,
        reset_ticket_supported: false,
    }
}

fn window(label: &str, used: f32, reset_in: i64, now: i64) -> QuotaWindow {
    QuotaWindow {
        kind: QuotaWindowKind::Custom,
        label: label.into(),
        used_percent: used,
        // Deliberately stale: the view must recompute from `reset_at_unix`.
        remaining_secs: Some(528_122),
        reset_at_unix: Some(now + reset_in),
    }
}

fn render(state: &AppState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, state)).unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn usage_state() -> AppState {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let config = AppConfig {
        providers: vec![
            provider("codex", ProviderKind::CodexCli),
            provider("claude", ProviderKind::ClaudeCli),
            provider("openai", ProviderKind::OpenAiCompat),
        ],
        ..AppConfig::default()
    };
    let mut state = AppState::new(config);
    state.light_terminal = false;
    let d = &mut state.dashboard;
    d.usage = vec![
        UsageSnapshot {
            provider_id: "codex".into(),
            captured_at_unix: now,
            windows: vec![window("5h Window", 42.0, 2 * 3600 + 19 * 60 + 30, now)],
            reset_tickets: vec![],
            source_note: Some("Plan: Plus".into()),
        },
        UsageSnapshot {
            provider_id: "claude".into(),
            captured_at_unix: now - 240,
            windows: vec![window(
                "Weekly (Opus)",
                91.0,
                6 * 86_400 + 2 * 3600 + 30,
                now,
            )],
            reset_tickets: vec![],
            source_note: None,
        },
    ];
    d.usage_meta.insert(
        "claude".into(),
        UsageMeta {
            fetched_at_unix: Some(now - 240),
            stale: true,
            error: Some("usage request rate limited".into()),
            backoff_until_unix: Some(now + 200),
        },
    );
    d.usage_meta.insert(
        "codex".into(),
        UsageMeta {
            fetched_at_unix: Some(now - 5),
            ..UsageMeta::default()
        },
    );
    state.modal = ActiveModal::Usage;
    state
}

#[test]
fn usage_shows_every_provider_with_cached_errors_and_live_countdowns() {
    let screen = render(&usage_state(), 120, 60);
    for expected in [
        "codex",
        "claude",
        "openai",
        "Plan: Plus",
        "42% used",
        "(58% left)",
        "91% used",
        "resets in 2h 19m ·",
        "resets in 6d 2h ·",
        "cached 4m ago",
        "rate-limited, retry in 3m",
        "live quota unavailable: usage request rate limited",
        "no live quota endpoint",
    ] {
        assert!(screen.contains(expected), "missing {expected:?}:\n{screen}");
    }
    // The frozen `remaining_secs` must never leak as a raw seconds countdown.
    assert!(!screen.contains("528122"), "{screen}");
    // Providers with live quota windows are listed before API-only providers.
    let claude = screen.find("claude").unwrap();
    let openai = screen.find("openai").unwrap();
    assert!(claude < openai);
}

#[test]
fn usage_modal_scrolls_with_page_keys() {
    let mut state = usage_state();
    let viewport = Rect::new(0, 0, 100, 18);
    let top = render(&state, 100, 18);
    state.handle_key(KeyCode::PageDown, KeyModifiers::NONE, viewport);
    assert!(state.dashboard.usage_scroll > 0);
    let scrolled = render(&state, 100, 18);
    assert_ne!(top, scrolled);
    state.handle_key(KeyCode::Home, KeyModifiers::NONE, viewport);
    assert_eq!(state.dashboard.usage_scroll, 0);
}
