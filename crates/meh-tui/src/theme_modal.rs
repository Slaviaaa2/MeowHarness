//! `/theme` modal: three tabs (presets, HSL/hex colors, style & layout) with live preview.
//!
//! Browse mode moves between rows and tabs. Enter on a color or style row starts an edit, which
//! previews each step on the live config; Enter saves it and Esc reverts it to the snapshot taken
//! when the edit began.

use crate::{
    theme::{self, ThemeSliderState, UiPalette, PRESETS},
    view, ActiveModal, AppState,
};
use crossterm::event::{KeyCode, KeyModifiers};
use meh_core::{parse_hex_rgb, ThemeConfig, ThemePreset};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};

const TABS: [&str; 3] = ["Presets", "Colors (HSL)", "Style & Layout"];
const MODAL_WIDTH: u16 = 80;
const MODAL_HEIGHT: u16 = 24;
const BAR_WIDTH: usize = 20;
const COLORS: &[&str] = &[
    "hue",
    "saturation",
    "lightness",
    "contrast_boost",
    "accent_hex",
    "surface_hex",
    "text_hex",
    "muted_hex",
    "border_hex",
    "success_hex",
    "warning_hex",
    "error_hex",
];
const STYLE: &[&str] = &[
    "appearance",
    "border_style",
    "density",
    "header_style",
    "spinner_style",
    "prompt_symbol",
    "user_label",
    "assistant_label",
    "show_footer_hints",
    "show_timestamps",
    "show_token_bar",
];
/// The first Colors rows are HSL sliders: label, maximum value and unit suffix.
const SLIDERS: [(&str, u16, &str); 4] = [
    ("Hue", 360, "°"),
    ("Saturation", 100, "%"),
    ("Lightness", 100, "%"),
    ("Contrast", 50, "%"),
];

fn fields(tab: usize) -> &'static [&'static str] {
    if tab == 1 {
        COLORS
    } else {
        STYLE
    }
}

fn row_count(tab: usize) -> usize {
    if tab == 0 {
        PRESETS.len()
    } else {
        fields(tab).len()
    }
}

fn is_slider(tab: usize, row: usize) -> bool {
    tab == 1 && row < SLIDERS.len()
}

/// Rows edited as free text (no slider, no enum or bool choices).
fn is_text_row(tab: usize, row: usize) -> bool {
    !is_slider(tab, row) && choices(fields(tab)[row]).is_empty()
}

fn choices(field: &str) -> Vec<&'static str> {
    match field {
        "appearance" => meh_core::ThemeAppearance::ALL
            .iter()
            .map(|x| x.label())
            .collect(),
        "border_style" => meh_core::BorderStyle::ALL
            .iter()
            .map(|x| x.label())
            .collect(),
        "density" => meh_core::UiDensity::ALL.iter().map(|x| x.label()).collect(),
        "header_style" => meh_core::HeaderStyle::ALL
            .iter()
            .map(|x| x.label())
            .collect(),
        "spinner_style" => meh_core::SpinnerStyle::ALL
            .iter()
            .map(|x| x.label())
            .collect(),
        "show_footer_hints" | "show_timestamps" | "show_token_bar" => vec!["true", "false"],
        _ => vec![],
    }
}

fn hex_label(field: &str) -> &'static str {
    match field {
        "accent_hex" => "Accent",
        "surface_hex" => "Surface",
        "text_hex" => "Text",
        "muted_hex" => "Muted",
        "border_hex" => "Border",
        "success_hex" => "Success",
        "warning_hex" => "Warning",
        "error_hex" => "Error",
        _ => "Color",
    }
}

/// The hex / text buffer while a free-text row is being edited.
pub(crate) fn text_field(app: &mut AppState) -> Option<&mut String> {
    let (tab, row) = (app.theme_slider.tab, app.theme_slider.selected_slider);
    if !is_editing(app) || !is_text_row(tab, row) {
        return None;
    }
    app.theme_error = None;
    Some(&mut app.theme_slider.buffer)
}

fn is_editing(app: &AppState) -> bool {
    app.theme_slider.edit_original.is_some()
}

/// Persist the live theme. On failure the modal stays open with the error shown inline.
fn save(app: &mut AppState) -> bool {
    match app.config.save_to_path(&app.config_path) {
        Ok(()) => {
            app.theme_slider.original = app.config.theme.clone();
            app.theme_error = None;
            true
        }
        Err(e) => {
            app.theme_error = Some(format!("Could not save theme — {e}"));
            false
        }
    }
}

pub(crate) fn handle_key(app: &mut AppState, key: KeyCode, modifiers: KeyModifiers) {
    if is_editing(app) {
        handle_edit_key(app, key, modifiers);
    } else {
        handle_browse_key(app, key);
    }
}

fn handle_browse_key(app: &mut AppState, key: KeyCode) {
    let tab = app.theme_slider.tab;
    let row = app.theme_slider.selected_slider;
    let count = row_count(tab);
    match key {
        KeyCode::Esc => {
            app.config.theme = app.theme_slider.original.clone();
            app.theme_error = None;
            app.modal = ActiveModal::None;
        }
        KeyCode::Left | KeyCode::BackTab => switch_tab(app, (tab + TABS.len() - 1) % TABS.len()),
        KeyCode::Right | KeyCode::Tab => switch_tab(app, (tab + 1) % TABS.len()),
        KeyCode::Up | KeyCode::Char('k') => select(app, (row + count - 1) % count),
        KeyCode::Down | KeyCode::Char('j') => select(app, (row + 1) % count),
        KeyCode::Enter if tab == 0 => {
            preview_selected_preset(app);
            save(app);
        }
        KeyCode::Enter => start_edit(app),
        KeyCode::Char('r') => reset_selected(app),
        _ => {}
    }
}

fn handle_edit_key(app: &mut AppState, key: KeyCode, modifiers: KeyModifiers) {
    let tab = app.theme_slider.tab;
    let row = app.theme_slider.selected_slider;
    let field = fields(tab)[row];
    match key {
        KeyCode::Esc => {
            if let Some(original) = app.theme_slider.edit_original.take() {
                app.config.theme = original;
            }
            app.theme_error = None;
        }
        KeyCode::Enter => commit_edit(app, field),
        KeyCode::Left | KeyCode::Right => {
            let shift = modifiers.contains(KeyModifiers::SHIFT);
            adjust_buffer(app, field, tab, row, key == KeyCode::Left, shift);
        }
        KeyCode::Backspace if is_text_row(tab, row) => {
            app.theme_slider.buffer.pop();
            app.theme_error = None;
        }
        KeyCode::Char(c) if is_text_row(tab, row) => {
            app.theme_slider.buffer.push(c);
            app.theme_error = None;
        }
        _ => {}
    }
}

fn switch_tab(app: &mut AppState, tab: usize) {
    app.config.theme = app.theme_slider.original.clone();
    app.theme_slider.tab = tab;
    app.theme_slider.selected_slider = 0;
}

fn select(app: &mut AppState, row: usize) {
    app.theme_slider.selected_slider = row;
    preview_selected_preset(app);
}

/// On the Presets tab, show the selected preset's colors on top of the saved theme.
fn preview_selected_preset(app: &mut AppState) {
    if app.theme_slider.tab != 0 {
        return;
    }
    let preset = PRESETS[app.theme_slider.selected_slider];
    app.config.theme = app.theme_slider.original.clone();
    app.config.theme.apply_preset_colors(preset);
}

fn start_edit(app: &mut AppState) {
    let tab = app.theme_slider.tab;
    if tab == 0 {
        return;
    }
    let field = fields(tab)[app.theme_slider.selected_slider];
    let value = app.config.theme.get_field(field).unwrap_or_default();
    // An unset hex override starts empty so typing a color does not append to "none".
    app.theme_slider.buffer = if ThemeConfig::HEX_FIELDS.contains(&field) && value == "none" {
        String::new()
    } else {
        value
    };
    app.theme_slider.edit_original = Some(app.config.theme.clone());
    app.theme_error = None;
}

fn commit_edit(app: &mut AppState, field: &str) {
    let mut candidate = app.config.theme.clone();
    match candidate.set_field(field, &app.theme_slider.buffer) {
        Ok(()) => {
            app.config.theme = candidate;
            if save(app) {
                app.theme_slider.edit_original = None;
            }
        }
        Err(error) => app.theme_error = Some(error),
    }
}

/// Step the edited value: enum and bool rows cycle, HSL sliders move by 1 (10 with Shift).
/// Text rows ignore arrows. The live preview follows every step.
fn adjust_buffer(
    app: &mut AppState,
    field: &str,
    tab: usize,
    row: usize,
    backwards: bool,
    shift: bool,
) {
    let delta: i32 = if backwards { -1 } else { 1 };
    let options = choices(field);
    let buffer = &mut app.theme_slider.buffer;
    if !options.is_empty() {
        let index = options
            .iter()
            .position(|v| *v == buffer.as_str())
            .unwrap_or(0) as i32;
        let next = (index + delta).rem_euclid(options.len() as i32) as usize;
        *buffer = options[next].to_string();
    } else if is_slider(tab, row) {
        let (_, max, _) = SLIDERS[row];
        let step = if shift { 10 } else { 1 };
        let current: i32 = buffer.parse().unwrap_or(0);
        *buffer = (current + delta * step)
            .clamp(0, i32::from(max))
            .to_string();
    } else {
        return;
    }
    // Values come from the modal's own option lists or clamped ranges, so this cannot fail.
    let _ = app.config.theme.set_field(field, &app.theme_slider.buffer);
}

/// `r` resets the selected row to its default, or the whole theme on the Presets tab.
fn reset_selected(app: &mut AppState) {
    let tab = app.theme_slider.tab;
    if tab == 0 {
        app.config.theme = ThemeConfig::default();
    } else {
        let field = fields(tab)[app.theme_slider.selected_slider];
        if let Some(value) = ThemeConfig::default().get_field(field) {
            let _ = app.config.theme.set_field(field, &value);
        }
    }
    save(app);
}

pub(crate) fn draw(frame: &mut Frame, app: &AppState) {
    let palette = UiPalette::for_config(&app.config.theme, app.light_terminal);
    let area = view::centered(MODAL_WIDTH, MODAL_HEIGHT, frame.area());
    frame.render_widget(Clear, area);
    let block = view::popup_panel(&app.config.theme, " Theme (/theme) ", &palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [tabs, rule, body, footer_rule, preview, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    frame.render_widget(Paragraph::new(tab_line(app, &palette)), tabs);
    frame.render_widget(Paragraph::new(rule_line(rule.width, &palette)), rule);

    let rows = body_rows(app, &palette);
    let start = view::scroll_window(
        app.theme_slider.selected_slider,
        rows.len(),
        body.height as usize,
    ) as usize;
    let visible: Vec<Line> = rows
        .into_iter()
        .skip(start)
        .take(body.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), body);

    frame.render_widget(
        Paragraph::new(rule_line(footer_rule.width, &palette)),
        footer_rule,
    );
    frame.render_widget(Paragraph::new(preview_line(app, &palette)), preview);
    frame.render_widget(Paragraph::new(footer_line(app, &palette)), footer);
}

fn tab_line(app: &AppState, palette: &UiPalette) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, title) in TABS.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" │ ", Style::default().fg(palette.border)));
        }
        let style = if index == app.theme_slider.tab {
            Style::default()
                .fg(palette.surface)
                .bg(palette.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette.text_muted)
        };
        spans.push(Span::styled(format!(" {title} "), style));
    }
    Line::from(spans)
}

fn rule_line(width: u16, palette: &UiPalette) -> Line<'static> {
    Line::styled(
        "─".repeat(usize::from(width)),
        Style::default().fg(palette.border),
    )
}

fn body_rows(app: &AppState, palette: &UiPalette) -> Vec<Line<'static>> {
    let selected = app.theme_slider.selected_slider;
    match app.theme_slider.tab {
        0 => PRESETS
            .iter()
            .enumerate()
            .map(|(row, preset)| preset_row(app, *preset, row == selected, palette))
            .collect(),
        1 => COLORS
            .iter()
            .enumerate()
            .map(|(row, field)| color_row(app, row, field, row == selected, palette))
            .collect(),
        _ => STYLE
            .iter()
            .enumerate()
            .map(|(row, field)| style_row(app, field, row == selected, palette))
            .collect(),
    }
}

fn marker(selected: bool, editing: bool, palette: &UiPalette) -> Span<'static> {
    match (selected, editing) {
        (true, true) => Span::styled(
            "✎ ",
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ),
        (true, false) => Span::styled(
            "› ",
            Style::default()
                .fg(palette.accent_glow)
                .add_modifier(Modifier::BOLD),
        ),
        (false, _) => Span::raw("  "),
    }
}

fn row_style(selected: bool, palette: &UiPalette) -> Style {
    if selected {
        Style::default()
            .fg(palette.accent_glow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.text_primary)
    }
}

fn preset_row(
    app: &AppState,
    preset: ThemePreset,
    selected: bool,
    palette: &UiPalette,
) -> Line<'static> {
    let preset_palette =
        UiPalette::for_config(&ThemeConfig::from_preset(preset), app.light_terminal);
    let saved = if app.theme_slider.original.preset == preset {
        "●"
    } else {
        " "
    };
    let mut spans = vec![
        marker(selected, false, palette),
        Span::styled(format!("{saved} "), Style::default().fg(palette.accent)),
        Span::styled(
            format!("{:<18}", preset.label()),
            row_style(selected, palette),
        ),
    ];
    for color in [
        preset_palette.accent,
        preset_palette.accent_soft,
        preset_palette.accent_glow,
        preset_palette.border,
    ] {
        spans.push(Span::styled("██", Style::default().fg(color)));
    }
    Line::from(spans)
}

fn color_row(
    app: &AppState,
    row: usize,
    field: &str,
    selected: bool,
    palette: &UiPalette,
) -> Line<'static> {
    let editing = selected && is_editing(app);
    let value = if editing {
        app.theme_slider.buffer.clone()
    } else {
        app.config.theme.get_field(field).unwrap_or_default()
    };
    let style = row_style(selected, palette);
    let mut spans = vec![marker(selected, editing, palette)];
    if row < SLIDERS.len() {
        let (label, max, unit) = SLIDERS[row];
        let level = value.parse::<u16>().unwrap_or(0);
        spans.push(Span::styled(format!("{label:<12}"), style));
        spans.push(Span::styled(
            format!("[{}]", ThemeSliderState::render_bar(level, max, BAR_WIDTH)),
            Style::default().fg(palette.accent),
        ));
        spans.push(Span::styled(format!(" {level}{unit}"), style));
    } else {
        let (text, text_style) = if editing && value.is_empty() {
            (
                "#RRGGBB · empty clears".to_string(),
                Style::default().fg(palette.text_muted),
            )
        } else if editing {
            (format!("{value}▏"), style)
        } else if value == "none" {
            (
                "none (derived)".to_string(),
                Style::default().fg(palette.text_muted),
            )
        } else {
            (value.clone(), style)
        };
        spans.push(Span::styled(format!("{:<12}", hex_label(field)), style));
        spans.push(Span::styled(format!("{text:<24}"), text_style));
        if let Some(color) = parse_hex_rgb(&value) {
            spans.push(Span::styled(
                "██",
                Style::default().fg(theme::rgb_color(color)),
            ));
        }
    }
    Line::from(spans)
}

fn style_row(app: &AppState, field: &str, selected: bool, palette: &UiPalette) -> Line<'static> {
    let editing = selected && is_editing(app);
    let style = row_style(selected, palette);
    let value = match (editing, choices(field).is_empty()) {
        (true, true) => format!("{}▏", app.theme_slider.buffer),
        (true, false) => format!("‹ {} ›", app.theme_slider.buffer),
        (false, _) => app.config.theme.get_field(field).unwrap_or_default(),
    };
    Line::from(vec![
        marker(selected, editing, palette),
        Span::styled(format!("{field:<18}"), style),
        Span::styled(value, style),
    ])
}

/// Sample of the chat palette, rendered with the live (possibly previewed) theme.
fn preview_line(app: &AppState, palette: &UiPalette) -> Line<'static> {
    let theme = &app.config.theme;
    let separator = || Span::styled(" · ", Style::default().fg(palette.text_muted));
    Line::from(vec![
        Span::styled(
            format!("● {}", theme.assistant_label),
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ),
        separator(),
        Span::styled(
            format!("{} {}", theme.prompt_symbol, theme.user_label),
            Style::default().fg(palette.accent_glow),
        ),
        separator(),
        Span::styled("ok", Style::default().fg(palette.success)),
        separator(),
        Span::styled("warn", Style::default().fg(palette.warning)),
        separator(),
        Span::styled("err", Style::default().fg(palette.error)),
    ])
}

fn footer_line(app: &AppState, palette: &UiPalette) -> Line<'static> {
    match &app.theme_error {
        Some(error) => Line::styled(error.clone(), Style::default().fg(palette.error)),
        None if is_editing(app) => Line::styled(
            "←/→ adjust (Shift ±10) · type · Enter save · Esc revert",
            Style::default().fg(palette.text_muted),
        ),
        None => Line::styled(
            "←/→/Tab tabs · ↑/↓ select · Enter edit/apply · r reset · Esc close",
            Style::default().fg(palette.text_muted),
        ),
    }
}
