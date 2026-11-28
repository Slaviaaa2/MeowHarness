//! Tests for the `/search` slash command: parsing, dispatch, events, completion and rendering.

use super::*;
use ratatui::{backend::TestBackend, buffer::Cell};

const VIEWPORT: Rect = Rect::new(0, 0, 100, 26);

fn app() -> AppState {
    let mut state = AppState::new(AppConfig::default());
    state.light_terminal = false;
    state
}

fn screen(state: &AppState) -> String {
    let mut terminal = Terminal::new(TestBackend::new(VIEWPORT.width, VIEWPORT.height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, state)).unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn submit(state: &mut AppState, input: &str) {
    state.input = input.into();
    state.submit_input();
}

fn queued(state: &mut AppState) -> Vec<DashboardAction> {
    state.dashboard.actions.drain(..).collect()
}

fn type_text(state: &mut AppState, text: &str) {
    for ch in text.chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, VIEWPORT);
    }
}

/// Completion popup labels after typing `input` into a fresh composer.
fn completions(input: &str) -> Vec<String> {
    let mut state = app();
    type_text(&mut state, input);
    state
        .completion
        .popup
        .as_ref()
        .map(|popup| popup.suggestions.iter().map(|s| s.label.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn parse_search_args_sets_every_field() {
    let parsed = commands::parse_search_args(
        "--provider tavily -n 3 --lang ja --time week --raw rust async",
    )
    .unwrap();
    assert_eq!(
        parsed,
        commands::SearchCommand {
            query: "rust async".into(),
            provider: Some("tavily".into()),
            max_results: Some(3),
            language: Some("ja".into()),
            time_range: Some("week".into()),
            include_raw_content: true,
        }
    );

    let long = commands::parse_search_args("-p exa --max 20 q").unwrap();
    assert_eq!(long.provider.as_deref(), Some("exa"));
    assert_eq!(long.max_results, Some(20));
    assert!(!long.include_raw_content);
}

#[test]
fn parse_search_args_treats_flags_after_the_query_as_query_words() {
    let parsed = commands::parse_search_args("cargo build --release").unwrap();
    assert_eq!(parsed.query, "cargo build --release");
    assert_eq!(parsed.provider, None);
    assert_eq!(parsed.max_results, None);
}

#[test]
fn parse_search_args_rejects_invalid_input() {
    for args in [
        "",
        "   ",
        "--raw",
        "-n 0 q",
        "-n 21 q",
        "-n x q",
        "--provider bing q",
        "--time today q",
        "--bogus q",
        "--provider",
    ] {
        assert!(
            commands::parse_search_args(args).is_err(),
            "{args:?} should be rejected"
        );
    }
}

#[test]
fn web_and_ws_aliases_resolve_to_search() {
    for input in ["/search foo", "/web foo", "/ws foo"] {
        let parsed = commands::parse(input).unwrap_or_else(|| panic!("{input} should parse"));
        assert_eq!(parsed.definition.name, "/search", "{input}");
        assert_eq!(parsed.args, "foo", "{input}");
    }
}

#[test]
fn submitting_search_queues_the_action_and_announces_it() {
    let mut state = app();
    submit(&mut state, "/search foo bar");
    assert_eq!(
        state.timeline.last(),
        Some(&TimelineEntry::System(
            "Searching the web for \"foo bar\"…".into()
        ))
    );
    let actions = queued(&mut state);
    match actions.as_slice() {
        [DashboardAction::WebSearch(search)] => assert_eq!(search.query, "foo bar"),
        other => panic!("expected one web search action, found {other:?}"),
    }
    assert!(!state.agent_busy);
}

#[test]
fn searching_while_the_agent_is_busy_neither_interrupts_nor_queues_a_prompt() {
    let mut state = app();
    state.agent_busy = true;
    submit(&mut state, "/ws foo");
    assert!(state.agent_busy);
    assert!(state.queued_prompts.is_empty());
    assert!(matches!(
        queued(&mut state).as_slice(),
        [DashboardAction::WebSearch(_)]
    ));
}

#[test]
fn search_without_a_query_reports_an_error_and_queues_nothing() {
    let mut state = app();
    submit(&mut state, "/search");
    assert!(
        matches!(state.timeline.last(), Some(TimelineEntry::Error(message)) if message.contains("Usage: /search")),
        "{:?}",
        state.timeline.last()
    );
    assert!(queued(&mut state).is_empty());
}

#[test]
fn web_search_result_event_pushes_a_system_entry() {
    let mut state = app();
    state.handle_event(TuiEvent::AssistantDelta("thinking".into()));
    state.handle_event(TuiEvent::WebSearchResult {
        query: "foo".into(),
        text: "Search results from rustxng:".into(),
    });
    assert_eq!(
        state.timeline.last(),
        Some(&TimelineEntry::System(
            "Search results from rustxng:".into()
        ))
    );
    // A later agent delta starts a new entry instead of appending to the results.
    state.handle_event(TuiEvent::AssistantDelta(" more".into()));
    assert_eq!(
        state.timeline.last(),
        Some(&TimelineEntry::Assistant(" more".into()))
    );
}

#[test]
fn web_search_error_event_pushes_an_error_entry() {
    let mut state = app();
    state.handle_event(TuiEvent::WebSearchError {
        query: "foo".into(),
        message: "all web search backends failed".into(),
    });
    match state.timeline.last() {
        Some(TimelineEntry::Error(message)) => {
            assert!(message.contains("foo"), "{message}");
            assert!(
                message.contains("all web search backends failed"),
                "{message}"
            );
        }
        other => panic!("expected an error entry, found {other:?}"),
    }
}

#[test]
fn completion_suggests_the_search_command_and_its_arguments() {
    for (input, expected) in [
        ("/sea", "/search"),
        ("/search --provider t", "tavily"),
        ("/search -p b", "brave"),
        ("/search --time w", "week"),
        ("/search --r", "--raw"),
        ("/web --time m", "month"),
    ] {
        let labels = completions(input);
        assert!(
            labels.iter().any(|label| label == expected),
            "{input:?} should suggest {expected:?}, got {labels:?}"
        );
    }
    assert_eq!(
        completions("/search --"),
        ["--provider", "--max", "--lang", "--time", "--raw"]
    );
    // Once the query has started, flags are query text: suggest nothing so Enter submits.
    assert!(completions("/search rust ").is_empty());
    assert!(completions("/search -n 3 rust --").is_empty());
    assert!(!completions("/search -n 3 --").is_empty());
}

#[test]
fn multi_line_search_results_render_every_line() {
    let lines = [
        "Search results from tavily:",
        "1. Tokio tutorial",
        "https://tokio.rs/tokio/tutorial",
        "An asynchronous runtime for Rust.",
        "2. Async book",
        "https://rust-lang.github.io/async-book/",
    ];
    let mut state = app();
    state.handle_event(TuiEvent::WebSearchResult {
        query: "rust async".into(),
        text: lines.join("\n"),
    });
    let rendered = screen(&state);
    for line in lines {
        assert!(rendered.contains(line), "missing {line:?}:\n{rendered}");
    }
}
