use super::*;
use crate::{theme::UiPalette, timeline::TimelineStyle};
use meh_core::{ThemeConfig, UiDensity};
use ratatui::{backend::TestBackend, buffer::Buffer, layout::Rect, Terminal};

const WIDTH: u16 = 40;
const VIEWPORT: Rect = Rect::new(0, 0, 100, 26);
const TOOL_DETAIL: &str = "cargo test\none\ntwo\nthree";

fn palette() -> UiPalette {
    UiPalette::for_config(&ThemeConfig::default(), false)
}

fn style_with(density: UiDensity) -> TimelineStyle {
    TimelineStyle {
        density,
        ..TimelineStyle::default()
    }
}

fn row_count(entries: &[TimelineEntry], density: UiDensity) -> usize {
    TimelineView::new(entries, WIDTH, &palette(), &style_with(density)).row_count()
}

/// Renders the timeline alone into a `width` x `height` buffer, one trimmed string per row.
fn render(entries: &[TimelineEntry], style: &TimelineStyle, width: u16, height: u16) -> String {
    let palette = palette();
    let view = TimelineView::new(entries, width, &palette, style);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(move |frame| view.draw(frame, frame.area(), 0))
        .unwrap();
    buffer_rows(terminal.backend().buffer()).join("\n")
}

fn buffer_rows(buffer: &Buffer) -> Vec<String> {
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| {
            row.iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

#[test]
fn density_controls_blank_rows_between_entries() {
    let entries = [
        TimelineEntry::User("first".into()),
        TimelineEntry::Assistant("second".into()),
        TimelineEntry::ToolCall {
            name: "read_file".into(),
            detail: "src/lib.rs".into(),
        },
    ];
    let compact = row_count(&entries, UiDensity::Compact);
    let comfortable = row_count(&entries, UiDensity::Comfortable);
    let spacious = row_count(&entries, UiDensity::Spacious);
    // Compact: two-row turns back to back. Comfortable: one blank between entries.
    // Spacious: additionally a blank after the user and assistant headers.
    assert_eq!((compact, comfortable, spacious), (5, 7, 9));
}

#[test]
fn user_turns_use_accent_rail_and_custom_label() {
    let style = TimelineStyle {
        user_label: "Ryo".into(),
        ..TimelineStyle::default()
    };
    let out = render(
        &[TimelineEntry::User("hello there".into())],
        &style,
        WIDTH,
        4,
    );
    assert!(out.contains("❯ Ryo"), "{out}");
    assert!(out.contains("▎ hello there"), "{out}");
    assert!(!out.contains("You"), "{out}");
}

#[test]
fn wrapped_user_lines_repeat_the_rail() {
    let out = render(
        &[TimelineEntry::User("alpha beta gamma delta".into())],
        &TimelineStyle::default(),
        12,
        6,
    );
    let rows: Vec<&str> = out.lines().collect();
    assert_eq!(rows[0], "❯ You");
    assert_eq!(rows[1], "▎ alpha beta");
    assert_eq!(rows[2], "▎ gamma");
    assert_eq!(rows[3], "▎ delta");
}

#[test]
fn assistant_header_uses_configured_label() {
    let entries = [TimelineEntry::Assistant("hi".into())];
    let out = render(&entries, &TimelineStyle::default(), WIDTH, 3);
    assert!(out.contains("● Meow"), "{out}");

    let style = TimelineStyle {
        assistant_label: "Nyan".into(),
        ..TimelineStyle::default()
    };
    let out = render(&entries, &style, WIDTH, 3);
    assert!(out.contains("● Nyan"), "{out}");
}

#[test]
fn fenced_code_is_framed_with_its_language() {
    let entries = [TimelineEntry::Assistant(
        "```rust\nfn main() {}\n```".into(),
    )];
    let out = render(&entries, &TimelineStyle::default(), WIDTH, 6);
    assert!(out.contains("╭─ rust"), "{out}");
    assert!(out.contains("│ fn main() {}"), "{out}");
    assert!(out.contains("╰─"), "{out}");
}

#[test]
fn markdown_headings_blockquotes_and_lists_are_refined() {
    let entries = [TimelineEntry::Assistant(
        "# Title\n\n> quoted text\n\n- one\n- two".into(),
    )];
    let out = render(&entries, &TimelineStyle::default(), WIDTH, 8);
    assert!(out.contains("Title"), "{out}");
    assert!(!out.contains('#'), "{out}");
    assert!(out.contains("▎ quoted text"), "{out}");
    assert!(out.contains("• one"), "{out}");
    assert!(out.contains("• two"), "{out}");
}

#[test]
fn system_and_error_entries_stay_plain() {
    let entries = [
        TimelineEntry::System("note: saved".into()),
        TimelineEntry::Error("boom".into()),
    ];
    let out = render(&entries, &TimelineStyle::default(), WIDTH, 4);
    // Default density (comfortable) separates the two entries with one blank row.
    assert_eq!(out.lines().collect::<Vec<_>>(), ["note: saved", "", "boom"]);
}

#[test]
fn tool_card_compact_hides_extra_lines_behind_expand_hint() {
    let entries = [TimelineEntry::ToolCall {
        name: "shell".into(),
        detail: TOOL_DETAIL.into(),
    }];
    let compact = render(&entries, &TimelineStyle::default(), WIDTH, 8);
    assert!(compact.contains("⏺ Shell(cargo test)"), "{compact}");
    assert!(compact.contains("⎿ one"), "{compact}");
    assert!(compact.contains("two"), "{compact}");
    assert!(!compact.contains("three"), "{compact}");
    assert!(
        compact.contains("… +1 lines (ctrl+o to expand)"),
        "{compact}"
    );

    let style = TimelineStyle {
        tools_expanded: true,
        ..TimelineStyle::default()
    };
    let expanded = render(&entries, &style, WIDTH, 8);
    assert!(expanded.contains("    three"), "{expanded}");
    assert!(!expanded.contains("ctrl+o"), "{expanded}");
}

#[test]
fn tool_card_header_truncates_long_summaries() {
    let entries = [TimelineEntry::ToolCall {
        name: "read_file".into(),
        detail: "a/very/long/path/that/keeps/going/and/going/forever.rs".into(),
    }];
    let out = render(&entries, &TimelineStyle::default(), 24, 2);
    let header = out.lines().next().unwrap_or_default();
    assert!(header.starts_with("⏺ Read("), "{out}");
    assert!(header.ends_with("…)"), "{out}");
}

#[test]
fn ctrl_o_toggles_tool_cards_without_touching_the_composer() {
    let mut state = AppState::new(AppConfig::default());
    state.light_terminal = false;
    state.handle_event(TuiEvent::Entry(TimelineEntry::ToolCall {
        name: "shell".into(),
        detail: TOOL_DETAIL.into(),
    }));
    state.input = "draft".into();
    state.agent_busy = true;

    let mut terminal = Terminal::new(TestBackend::new(VIEWPORT.width, VIEWPORT.height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, &state)).unwrap();
    let compact = buffer_rows(terminal.backend().buffer()).join("\n");
    assert!(compact.contains("ctrl+o to expand"), "{compact}");
    assert!(!compact.contains("three"), "{compact}");

    state.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL, VIEWPORT);
    assert!(state.tools_expanded);
    assert_eq!(state.input, "draft");
    terminal.draw(|frame| draw_ui(frame, &state)).unwrap();
    let expanded = buffer_rows(terminal.backend().buffer()).join("\n");
    assert!(expanded.contains("three"), "{expanded}");

    state.handle_key(KeyCode::Char('O'), KeyModifiers::CONTROL, VIEWPORT);
    assert!(!state.tools_expanded);
    assert_eq!(state.input, "draft");
}
