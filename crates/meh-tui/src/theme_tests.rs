//! Tests for the `/theme` modal, `/theme` subcommands, completion, and `ThemeUpdated`.

use super::*;
use crate::theme::PRESETS;
use meh_core::{BorderStyle, ThemeConfig, ThemePreset};
use ratatui::{
    backend::TestBackend,
    buffer::{Buffer, Cell},
};
use std::path::Path;
use tempfile::tempdir;

fn app(dir: &Path) -> AppState {
    let mut state = AppState::new(AppConfig::default());
    state.light_terminal = false;
    state.config_path = dir.join("config.toml");
    state
}

fn key(state: &mut AppState, code: KeyCode) {
    state.handle_key(code, KeyModifiers::NONE, Rect::new(0, 0, 100, 30));
}

fn shift(state: &mut AppState, code: KeyCode) {
    state.handle_key(code, KeyModifiers::SHIFT, Rect::new(0, 0, 100, 30));
}

fn type_text(state: &mut AppState, text: &str) {
    for ch in text.chars() {
        key(state, KeyCode::Char(ch));
    }
}

fn submit(state: &mut AppState, input: &str) {
    state.input = input.into();
    state.submit_input();
}

/// Types `/theme`, dismisses the completion popup, and submits it to open the modal.
fn open_theme(state: &mut AppState) {
    type_text(state, "/theme");
    key(state, KeyCode::Esc);
    key(state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
}

fn saved(path: &Path) -> ThemeConfig {
    AppConfig::load_from_path(path).unwrap().theme
}

fn last_system(state: &AppState) -> String {
    match state.timeline.last() {
        Some(TimelineEntry::System(message)) => message.clone(),
        other => panic!("expected a system notice, found {other:?}"),
    }
}

fn last_error(state: &AppState) -> String {
    match state.timeline.last() {
        Some(TimelineEntry::Error(message)) => message.clone(),
        other => panic!("expected an error entry, found {other:?}"),
    }
}

fn render(state: &AppState, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw_ui(frame, state)).unwrap();
    terminal.backend().buffer().clone()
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

#[test]
fn tabs_switch_with_arrows_tab_and_backtab() {
    let dir = tempdir().unwrap();
    let mut state = app(dir.path());
    open_theme(&mut state);
    assert_eq!(state.theme_slider.tab, 0);

    key(&mut state, KeyCode::Right);
    assert_eq!(state.theme_slider.tab, 1);
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.theme_slider.tab, 2);
    key(&mut state, KeyCode::Tab);
    assert_eq!(state.theme_slider.tab, 0);
    key(&mut state, KeyCode::Left);
    assert_eq!(state.theme_slider.tab, 2);
    key(&mut state, KeyCode::BackTab);
    assert_eq!(state.theme_slider.tab, 1);
    key(&mut state, KeyCode::Left);
    assert_eq!(state.theme_slider.tab, 0);
}

#[test]
fn selection_wraps_at_both_ends_on_every_tab() {
    let dir = tempdir().unwrap();
    let mut state = app(dir.path());
    open_theme(&mut state);
    let presets = PRESETS.len();

    key(&mut state, KeyCode::Up);
    assert_eq!(state.theme_slider.selected_slider, presets - 1);
    key(&mut state, KeyCode::Down);
    assert_eq!(state.theme_slider.selected_slider, 0);
    key(&mut state, KeyCode::Char('j'));
    assert_eq!(state.theme_slider.selected_slider, 1);
    key(&mut state, KeyCode::Char('k'));
    assert_eq!(state.theme_slider.selected_slider, 0);

    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Up);
    assert_eq!(state.theme_slider.selected_slider, 11);
    key(&mut state, KeyCode::Down);
    assert_eq!(state.theme_slider.selected_slider, 0);
}

#[test]
fn preset_preview_follows_selection_and_enter_persists_and_keeps_style() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    submit(&mut state, "/theme set border_style double");
    open_theme(&mut state);
    let on_disk = saved(&path);

    key(&mut state, KeyCode::Down);
    assert_eq!(state.config.theme.preset, ThemePreset::RoseQuartz);
    assert_eq!(saved(&path), on_disk, "moving the selection must not save");

    key(&mut state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
    assert_eq!(saved(&path).preset, ThemePreset::RoseQuartz);
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("rose_quartz"));
    assert_eq!(saved(&path).border_style, BorderStyle::Double);
    assert_eq!(state.theme_slider.original, state.config.theme);
}

#[test]
fn preset_preview_is_reverted_by_esc_without_enter() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    let original = state.config.theme.clone();

    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Down);
    assert_eq!(state.config.theme.preset, ThemePreset::PeachMilk);

    key(&mut state, KeyCode::Esc);
    assert_eq!(state.modal, ActiveModal::None);
    assert_eq!(state.config.theme, original);
    assert!(!path.exists());
}

#[test]
fn colors_slider_enter_arrows_enter_persists_hue_and_marks_custom() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Right);
    let hue = state.config.theme.hue;

    key(&mut state, KeyCode::Enter);
    for _ in 0..3 {
        key(&mut state, KeyCode::Right);
    }
    assert_eq!(state.config.theme.hue, hue + 3, "live preview");
    key(&mut state, KeyCode::Enter);

    assert!(state.theme_slider.edit_original.is_none());
    assert_eq!(state.config.theme.hue, hue + 3);
    assert_eq!(state.config.theme.preset, ThemePreset::Custom);
    let persisted = saved(&path);
    assert_eq!(persisted.hue, hue + 3);
    assert_eq!(persisted.preset, ThemePreset::Custom);
}

#[test]
fn colors_slider_esc_reverts_live_value_to_the_value_before_editing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Right);
    let before = state.config.theme.clone();

    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Right);
    shift(&mut state, KeyCode::Right);
    assert_eq!(state.config.theme.hue, before.hue + 11, "live preview");
    key(&mut state, KeyCode::Esc);

    assert_eq!(state.config.theme, before);
    assert!(state.theme_slider.edit_original.is_none());
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
    assert!(!path.exists());
}

#[test]
fn style_enum_cycles_and_persists() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Down);
    assert_eq!(state.theme_slider.selected_slider, 1);

    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Right);
    assert_eq!(state.config.theme.border_style, BorderStyle::Plain);
    key(&mut state, KeyCode::Enter);

    assert_eq!(saved(&path).border_style, BorderStyle::Plain);
}

#[test]
fn text_rows_accept_typing_backspace_and_validate_on_enter() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Tab);
    for _ in 0..5 {
        key(&mut state, KeyCode::Down);
    }
    assert_eq!(state.theme_slider.selected_slider, 5);

    key(&mut state, KeyCode::Enter);
    assert_eq!(state.theme_slider.buffer, "❯");
    key(&mut state, KeyCode::Backspace);
    key(&mut state, KeyCode::Enter);
    assert!(state
        .theme_error
        .as_deref()
        .unwrap()
        .contains("prompt_symbol"));
    assert!(state.theme_slider.edit_original.is_some());

    type_text(&mut state, "»");
    assert!(state.theme_error.is_none(), "typing clears the error");
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.config.theme.prompt_symbol, "»");
    assert_eq!(saved(&path).prompt_symbol, "»");
}

#[test]
fn hex_edit_shows_error_keeps_editing_then_saves_valid_color() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Right);
    for _ in 0..4 {
        key(&mut state, KeyCode::Down);
    }
    assert_eq!(state.theme_slider.selected_slider, 4);

    key(&mut state, KeyCode::Enter);
    assert!(
        state.theme_slider.buffer.is_empty(),
        "unset hex starts empty"
    );
    type_text(&mut state, "#zzzzzz");
    key(&mut state, KeyCode::Enter);
    assert!(state.theme_error.as_deref().unwrap().contains("accent_hex"));
    assert!(state.theme_slider.edit_original.is_some());
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
    assert_eq!(state.config.theme.accent_hex, None);
    assert!(!path.exists());
    let screen = text(&render(&state, 100, 30));
    assert!(screen.contains("invalid color"), "{screen}");
    assert!(screen.contains('✎'), "{screen}");

    for _ in 0..7 {
        key(&mut state, KeyCode::Backspace);
    }
    type_text(&mut state, "#112233");
    key(&mut state, KeyCode::Enter);

    assert!(state.theme_slider.edit_original.is_none());
    assert!(state.theme_error.is_none());
    assert_eq!(state.config.theme.accent_hex.as_deref(), Some("#112233"));
    assert_eq!(saved(&path).accent_hex.as_deref(), Some("#112233"));
}

#[test]
fn r_resets_the_selected_row_to_its_default_and_persists() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Enter);
    key(&mut state, KeyCode::Right);
    key(&mut state, KeyCode::Enter);
    assert_eq!(saved(&path).border_style, BorderStyle::Plain);

    key(&mut state, KeyCode::Char('r'));
    assert_eq!(state.config.theme.border_style, BorderStyle::Rounded);
    assert_eq!(saved(&path).border_style, BorderStyle::Rounded);
}

#[test]
fn save_failure_keeps_the_modal_open_with_an_error_and_esc_reverts() {
    let dir = tempdir().unwrap();
    let mut state = app(dir.path());
    state.config_path = dir.path().into();
    let original = state.config.theme.clone();
    open_theme(&mut state);

    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Enter);
    assert_eq!(state.modal, ActiveModal::ThemeSlider);
    assert!(state.theme_error.is_some());
    assert!(text(&render(&state, 100, 30)).contains("Could not save theme"));

    key(&mut state, KeyCode::Esc);
    assert_eq!(state.config.theme, original);
    assert_eq!(state.modal, ActiveModal::None);
}

#[test]
fn theme_slash_commands_set_reset_and_presets_persist_or_report_errors() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut state = app(dir.path());

    submit(&mut state, "/theme set border_style double");
    assert_eq!(state.config.theme.border_style, BorderStyle::Double);
    assert_eq!(saved(&path).border_style, BorderStyle::Double);
    assert_eq!(last_system(&state), "Theme: border_style = double");

    let before = state.config.theme.clone();
    submit(&mut state, "/theme set hue 999");
    assert!(last_error(&state).contains("hue"));
    assert_eq!(state.config.theme, before);

    submit(&mut state, "/theme matcha");
    assert_eq!(state.config.theme.preset, ThemePreset::MatchaCream);
    assert_eq!(state.config.theme.border_style, BorderStyle::Double);
    assert_eq!(last_system(&state), "Theme set to Matcha Cream.");
    assert_eq!(saved(&path).preset, ThemePreset::MatchaCream);

    submit(&mut state, "/theme reset");
    assert_eq!(state.config.theme, ThemeConfig::default());
    assert_eq!(saved(&path), ThemeConfig::default());
    assert_eq!(last_system(&state), "Theme reset to default");
}

#[test]
fn theme_completion_suggests_fields_and_values() {
    fn labels_after(input: &str) -> Vec<String> {
        let dir = tempdir().unwrap();
        let mut state = app(dir.path());
        type_text(&mut state, input);
        completion_labels(&state)
    }

    let fields = labels_after("/theme set ");
    assert!(fields.contains(&"border_style".to_string()), "{fields:?}");
    assert!(fields.contains(&"accent_hex".to_string()), "{fields:?}");
    assert_eq!(
        labels_after("/theme set density "),
        ["comfortable", "compact", "spacious"]
    );
    assert!(labels_after("/theme ").contains(&"matcha-cream".to_string()));
}

#[test]
fn theme_updated_event_applies_theme_resets_open_modal_and_toasts() {
    let dir = tempdir().unwrap();
    let mut state = app(dir.path());
    open_theme(&mut state);
    key(&mut state, KeyCode::Tab);
    key(&mut state, KeyCode::Down);

    let mut theme = ThemeConfig::from_preset(ThemePreset::OceanBreeze);
    theme.border_style = BorderStyle::Double;
    state.handle_event(TuiEvent::ThemeUpdated(Box::new(theme.clone())));

    assert_eq!(state.config.theme, theme);
    assert_eq!(state.theme_slider.original, theme);
    assert_eq!(state.theme_slider.tab, 0);
    assert_eq!(state.theme_slider.selected_slider, 0);
    let (toast, _) = state.active_toast.as_ref().unwrap();
    assert_eq!(toast.title, "Theme updated");
    assert_eq!(toast.body, "Ocean Breeze · auto · double borders");
}

#[test]
fn modal_renders_three_tabs_and_presets_with_saved_marker_and_preview() {
    let dir = tempdir().unwrap();
    let mut state = app(dir.path());
    open_theme(&mut state);

    let buffer = render(&state, 100, 30);
    let screen = text(&buffer);
    for expected in [
        "Theme (/theme)",
        "Presets",
        "Colors (HSL)",
        "Style & Layout",
        "Matcha Cream",
        "● Meow",
        "❯ You",
    ] {
        assert!(screen.contains(expected), "{expected} missing:\n{screen}");
    }
    let saved_row = screen
        .lines()
        .find(|line| line.contains("Sakura Blush"))
        .unwrap();
    assert!(saved_row.contains('●'), "{saved_row}");
    let active_tab = cell(&buffer, " Presets ");
    assert_eq!(
        active_tab.bg,
        UiPalette::for_config(&state.config.theme, false).accent
    );

    key(&mut state, KeyCode::Right);
    let colors = text(&render(&state, 100, 30));
    assert!(colors.contains("Hue"), "{colors}");
    assert!(colors.contains('°'), "{colors}");
    assert!(colors.contains('━'), "{colors}");
    assert!(colors.contains("none (derived)"), "{colors}");

    key(&mut state, KeyCode::Right);
    let style = text(&render(&state, 100, 30));
    assert!(style.contains("border_style"), "{style}");
    assert!(style.contains("rounded"), "{style}");
}
