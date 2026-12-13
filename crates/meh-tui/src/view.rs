use crate::{
    commands,
    completion::{Completion, CompletionKind},
    dashboard::{
        catalog_models_for_provider, eligible_tickets, login_model_suggestion, model_picker_rows,
        provider_status_label, selectable_model_indices, ModelPickerRow, FILTERS, TEMPLATES,
    },
    theme::{self, UiPalette},
    timeline::{terminal_text, TimelineView},
    ActiveModal, AppState, PendingSecretPrompt, ToastNotification,
};
use meh_core::{
    format_context_window, format_model_ref, format_usd_rate, is_plan_covered_kind, BorderStyle,
    HeaderStyle, PermissionDecision, PermissionMode, PermissionPolicy, ThemeConfig,
    ToolPermissionOverride, UiDensity, MANAGED_TOOLS,
};
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
    Frame,
};
use serde_json::Value;
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;

fn composer_height(state: &AppState) -> u16 {
    let lines = state.input.split('\n').count().clamp(1, 6);
    // `Minimal` draws only the top border, so it needs one row less.
    let borders = if state.config.theme.border_style == BorderStyle::Minimal {
        1
    } else {
        2
    };
    lines as u16 + borders
}

fn activity_height(state: &AppState) -> u16 {
    u16::from(
        state.agent_busy
            || state.subagents.iter().any(|a| a.status.is_active())
            || state.shells.iter().any(|s| s.status.is_active()),
    )
}

fn shell_layout(area: Rect, state: &AppState) -> [Rect; 6] {
    let header = match state.config.theme.header_style {
        HeaderStyle::Full => 2,
        HeaderStyle::Minimal => 1,
        HeaderStyle::Hidden => 0,
    };
    Layout::vertical([
        Constraint::Length(header),
        Constraint::Min(0),
        Constraint::Length(activity_height(state)),
        Constraint::Length(u16::from(!state.queued_prompts.is_empty())),
        Constraint::Length(composer_height(state)),
        Constraint::Length(1),
    ])
    .areas(area)
}

/// Split the region between header and activity bar into the timeline and the docked approval
/// card. The card is as tall as its wrapped preview plus borders and options, within
/// `[7, 45% of the screen]`.
fn split_approval(area: Rect, screen_height: u16, state: &AppState) -> (Rect, Rect) {
    let height = state.pending_approval.as_ref().map_or(0, |approval| {
        let width = border_block(&state.config.theme).inner(area).width;
        let preview = approval_preview(&approval.name, &approval.arguments, &state.palette());
        let max = (u32::from(screen_height) * 45 / 100) as u16;
        wrapped_rows(preview, width)
            .saturating_add(5)
            .min(max)
            .max(7)
    });
    let [timeline, approval] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(height)]).areas(area);
    (timeline, approval)
}

/// Largest useful preview scroll for the pending approval card on a `viewport`-sized screen.
pub(crate) fn approval_max_scroll(viewport: Rect, state: &AppState) -> u16 {
    let Some(approval) = &state.pending_approval else {
        return 0;
    };
    let card = split_approval(shell_layout(viewport, state)[1], viewport.height, state).1;
    let inner = border_block(&state.config.theme).inner(card);
    let preview_height = inner.height.saturating_sub(3);
    let lines = approval_preview(&approval.name, &approval.arguments, &state.palette());
    wrapped_rows(lines, inner.width).saturating_sub(preview_height)
}

/// Rows `lines` occupy once wrapped to `width` columns.
fn wrapped_rows(lines: Vec<Line<'_>>, width: u16) -> u16 {
    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .line_count(width)
        .min(usize::from(u16::MAX)) as u16
}

pub(crate) fn timeline_area(area: Rect, state: &AppState) -> Rect {
    let timeline = split_approval(shell_layout(area, state)[1], area.height, state).0;
    let padding = if state.config.theme.density == UiDensity::Spacious {
        2
    } else {
        1
    };
    Rect {
        x: timeline.x.saturating_add(padding.min(timeline.width / 2)),
        width: timeline.width.saturating_sub(padding * 2),
        ..timeline
    }
}

/// Compute a vertical scroll offset that always keeps `selected` comfortably visible inside a
/// viewport of `visible_height` lines (keeping 1 line of context above when possible).
pub(crate) fn scroll_window(selected: usize, total: usize, visible_height: usize) -> u16 {
    if visible_height == 0 || total <= visible_height {
        return 0;
    }
    let max_scroll = total.saturating_sub(visible_height);
    let target = if selected + 1 >= visible_height {
        selected
            .saturating_add(2)
            .saturating_sub(visible_height)
            .min(max_scroll)
    } else {
        0
    };
    target.min(u16::MAX as usize) as u16
}

/// Render a full TUI frame (also usable directly with `TestBackend`).
pub fn draw_ui(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    let palette = state.palette();
    frame.render_widget(
        Block::default().style(
            Style::default()
                .fg(palette.text_primary)
                .bg(palette.surface),
        ),
        area,
    );

    let [header, timeline, activity, queued, composer, footer] = shell_layout(area, state);
    let (_, approval_area) = split_approval(timeline, area.height, state);
    let provider_model = match state.config.active_model_ref() {
        Some(active) => format!(
            "{}:{}",
            terminal_text(&active.provider_id),
            terminal_text(&active.model_id)
        ),
        None => match state
            .config
            .general
            .default_provider
            .as_deref()
            .and_then(|id| {
                state
                    .config
                    .providers
                    .iter()
                    .find(|p| p.id == id && p.enabled)
            })
            .or_else(|| state.config.providers.iter().find(|p| p.enabled))
        {
            Some(provider) => format!("{}:(unset)", terminal_text(&provider.id)),
            None => "No active provider".into(),
        },
    };
    let mode = terminal_text(&state.config.effective_permissions().display_badge());
    draw_header(frame, state, header, &provider_model, &mode, &palette);

    let inner = timeline_area(area, state);
    let view = TimelineView::new(
        &state.timeline,
        inner.width,
        &palette,
        &state.timeline_style(),
    );
    let offset = state.scroll_offset.min(view.max_offset(inner.height));
    if state.timeline.is_empty() {
        draw_welcome(frame, state, inner, &provider_model, &mode, &palette);
    } else {
        view.draw(frame, inner, offset);
    }

    if activity.height > 0 {
        draw_activity_bar(frame, state, activity, &palette);
    }

    draw_queue_strip(frame, state, queued, &palette);
    draw_composer(frame, state, composer, &palette);
    draw_status_bar(
        frame,
        state,
        footer,
        &format!("{provider_model} · {mode}"),
        offset,
        &palette,
    );

    // With a modal open (or no room in the timeline) the toast uses the header, or the status
    // bar when the header is hidden.
    let fallback = if header.height > 0 { header } else { footer };
    let toast_area = if state.modal == ActiveModal::None {
        let mut free = inner;
        if let Some(popup) = &state.completion.popup {
            draw_completion(frame, &state.config.theme, popup, inner, &palette);
            free.height = inner
                .height
                .saturating_sub(completion_height(popup, inner.height));
        }
        if free.height >= 3 {
            free
        } else {
            fallback
        }
    } else {
        fallback
    };
    if let Some(toast) = state.active_toast() {
        draw_toast(frame, &state.config.theme, toast, toast_area, &palette);
    }
    if state.modal != ActiveModal::None {
        draw_modal(frame, state, &palette);
    }
    if state.pending_approval.is_some() {
        draw_approval_card(frame, state, approval_area, &palette);
    }
    if let Some(secret) = &state.pending_secret {
        draw_secret_prompt(frame, &state.config.theme, secret, &palette);
    }
}

fn startup_summary(state: &AppState) -> String {
    use meh_core::StartupProviderState;
    let mut entries: Vec<_> = state.dashboard.startup.iter().collect();
    entries.sort_by_key(|(id, _)| *id);
    entries
        .into_iter()
        .map(|(id, status)| {
            let label = match status {
                StartupProviderState::Ready => "Ready".to_string(),
                StartupProviderState::RecoveredSinceLastSession { .. } => {
                    "Recovered since last session".to_string()
                }
                StartupProviderState::StillRateLimited {
                    remaining_secs,
                    has_reset_ticket,
                    ..
                } => format!(
                    "Rate limited {}{}",
                    remaining_secs
                        .map(|s| format!("{s}s"))
                        .unwrap_or_else(|| "unknown".into()),
                    if *has_reset_ticket {
                        " · ticket available"
                    } else {
                        ""
                    }
                ),
                StartupProviderState::NewlyRateLimited { remaining_secs, .. } => format!(
                    "Rate limited {}",
                    remaining_secs
                        .map(|s| format!("{s}s"))
                        .unwrap_or_else(|| "unknown".into())
                ),
                StartupProviderState::NeedsAttention(_) => "Needs attention".to_string(),
            };
            format!("{}: {label}", terminal_text(id))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `~`-abbreviated display form of `path`.
fn shorten_home(path: &Path, home: Option<&Path>) -> String {
    let relative = home
        .filter(|home| !home.as_os_str().is_empty())
        .and_then(|home| path.strip_prefix(home).ok());
    terminal_text(&match relative {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    })
}

fn display_cwd(state: &AppState) -> String {
    let home = std::env::var_os("HOME");
    shorten_home(&state.working_directory, home.as_deref().map(Path::new))
}

/// Cut `text` to at most `width` terminal cells, marking a cut with `…`.
/// `keep_end` drops the start instead (for paths).
fn truncate_to_width(text: &str, width: usize, keep_end: bool) -> String {
    if Line::raw(text).width() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut used = 1; // the ellipsis
    let mut kept: Vec<&str> = Vec::new();
    let mut graphemes: Vec<&str> = text.graphemes(true).collect();
    if keep_end {
        graphemes.reverse();
    }
    for grapheme in graphemes {
        used += Line::raw(grapheme).width();
        if used > width {
            break;
        }
        kept.push(grapheme);
    }
    if keep_end {
        kept.reverse();
        format!("…{}", kept.concat())
    } else {
        format!("{}…", kept.concat())
    }
}

fn background_pills(state: &AppState) -> String {
    let agents = state
        .subagents
        .iter()
        .filter(|a| a.status.is_active())
        .count();
    let shells = state.shells.iter().filter(|s| s.status.is_active()).count();
    let waiting = state
        .shells
        .iter()
        .filter(|s| s.status == meh_core::ShellStatus::Waiting)
        .count();
    let mut parts = Vec::new();
    if agents > 0 {
        parts.push(format!("● {agents} agents · /agents"));
    }
    if shells > 0 {
        parts.push(format!("● {shells} shells ({waiting} waiting) · /shells"));
    }
    parts.join("  ")
}

fn draw_header(
    frame: &mut Frame,
    state: &AppState,
    area: Rect,
    provider_model: &str,
    mode: &str,
    palette: &UiPalette,
) {
    if area.is_empty() {
        return;
    }
    let title = Span::styled(
        " (=^･ω･^=) Meow Harness",
        Style::default()
            .fg(palette.accent_glow)
            .add_modifier(Modifier::BOLD),
    );
    let model = Style::default().fg(palette.text_primary);
    let badge = Span::styled(
        format!(" {mode} "),
        Style::default()
            .fg(palette.surface)
            .bg(palette.accent)
            .add_modifier(Modifier::BOLD),
    );
    if state.config.theme.header_style == HeaderStyle::Minimal {
        let separator = Span::styled(" · ", Style::default().fg(palette.text_muted));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                title,
                separator.clone(),
                Span::styled(provider_model.to_string(), model),
                separator,
                badge,
                Span::styled(
                    format!("  {}", background_pills(state)),
                    Style::default().fg(palette.accent),
                ),
            ])),
            area,
        );
        return;
    }

    let first = Line::from(vec![
        title,
        Span::styled(format!("  {provider_model}"), model),
    ]);
    // Two cells of gap before the cwd and one of margin after it.
    let room = usize::from(area.width).saturating_sub(first.width() + 3);
    let second = Line::from(vec![
        Span::raw(" "),
        badge,
        Span::styled(
            format!("  Providers: {}", state.config.providers.len()),
            Style::default().fg(palette.text_muted),
        ),
        Span::styled(
            format!("  {}  {}", startup_summary(state), background_pills(state)),
            Style::default().fg(palette.accent_soft),
        ),
    ]);
    frame.render_widget(Paragraph::new(vec![first, second]), area);
    if room >= 4 {
        let cwd = format!("{} ", truncate_to_width(&display_cwd(state), room, true));
        let width = Line::raw(cwd.as_str()).width() as u16;
        frame.render_widget(
            Paragraph::new(cwd)
                .alignment(Alignment::Right)
                .style(Style::default().fg(palette.text_muted)),
            Rect::new(area.right().saturating_sub(width), area.y, width, 1),
        );
    }
}

fn draw_welcome(
    frame: &mut Frame,
    state: &AppState,
    area: Rect,
    provider_model: &str,
    mode: &str,
    palette: &UiPalette,
) {
    let muted = Style::default().fg(palette.text_muted);
    let field = |label: &'static str, value: String| {
        Line::from(vec![
            Span::styled(label, muted),
            Span::styled(value, Style::default().fg(palette.text_primary)),
        ])
    };
    let mut lines = vec![
        Line::styled(
            "✻ Welcome to Meow Harness",
            Style::default()
                .fg(palette.accent_glow)
                .add_modifier(Modifier::BOLD),
        ),
        field("cwd: ", display_cwd(state)),
        field("model: ", provider_model.to_string()),
        field("mode: ", mode.to_string()),
        Line::styled(
            "Shift+Tab cycle permissions · /model switch model · /config settings · /theme style · /help",
            muted,
        ),
    ];
    if state.config.providers.is_empty() {
        lines.insert(
            1,
            Line::styled(
                "→ No provider yet: run /login to paste an API key or use a local Claude/Codex/OpenCode CLI.",
                Style::default().fg(palette.warning),
            ),
        );
    }
    let block = border_block(&state.config.theme).border_style(Style::default().fg(palette.border));
    let inner = block.inner(area);
    let chrome = area.height.saturating_sub(inner.height);
    let height = wrapped_rows(lines.clone(), inner.width)
        .saturating_add(chrome)
        .min(area.height);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        Rect { height, ..area },
    );
}

fn draw_queue_strip(frame: &mut Frame, state: &AppState, area: Rect, palette: &UiPalette) {
    let Some(next) = state.queued_prompts.front() else {
        return;
    };
    let prefix = format!("↳ Queued ({}): ", state.queued_prompts.len());
    let suffix = " · Esc edits";
    let room = usize::from(area.width)
        .saturating_sub(Line::raw(prefix.as_str()).width() + Line::raw(suffix).width());
    let first = terminal_text(next.lines().next().unwrap_or(""));
    frame.render_widget(
        Paragraph::new(format!(
            "{prefix}{}{suffix}",
            truncate_to_width(&first, room, false)
        ))
        .style(Style::default().fg(palette.accent_soft)),
        area,
    );
}

fn compact_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=999_999 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

fn draw_status_bar(
    frame: &mut Frame,
    state: &AppState,
    area: Rect,
    identity: &str,
    offset: usize,
    palette: &UiPalette,
) {
    let theme = &state.config.theme;
    let effort = state.config.general.reasoning_effort;
    let effort_seg = if effort != meh_core::ReasoningEffort::Auto {
        format!(" · effort:{}", effort.canonical_name())
    } else {
        String::new()
    };
    let tools = state.config.general.cli_tool_mode;
    let tools_seg = if tools != meh_core::CliToolMode::default() {
        format!(" · tools:{}", tools.canonical_name())
    } else {
        String::new()
    };
    let branch_seg = state
        .git_branch
        .as_deref()
        .map(|branch| format!(" · ⎇ {}", terminal_text(branch)))
        .unwrap_or_default();
    let segments = format!("{identity}{branch_seg}{effort_seg}{tools_seg}");
    let mut left = if offset == 0 {
        format!("{segments} · Latest")
    } else {
        format!("{segments} · ↑ {offset} rows")
    };
    let tokens = state.dashboard.history.total_tokens.total();
    if theme.show_token_bar && tokens > 0 {
        left.push_str(&format!(" · tokens: {} total", compact_count(tokens)));
    }
    let style = Style::default().fg(palette.text_muted);
    let left_width = Line::raw(left.as_str()).width();
    frame.render_widget(Paragraph::new(left).style(style), area);

    let room = usize::from(area.width).saturating_sub(left_width + 2);
    if !theme.show_footer_hints || room < 8 {
        return;
    }
    let newline = format_chord_label(&state.config.keybindings.newline);
    // `ctrl+t effort` is the first hint dropped: it only appears when the full list fits.
    let full_hints = format!(
        "shift+tab mode · ctrl+o tools · ctrl+t effort · pgup/pgdn scroll · {newline} newline · /help"
    );
    let hints = if Line::raw(full_hints.as_str()).width() <= room {
        full_hints
    } else {
        format!("shift+tab mode · ctrl+o tools · pgup/pgdn scroll · {newline} newline · /help")
    };
    let hints = truncate_to_width(&hints, room, false);
    let width = Line::raw(hints.as_str()).width() as u16;
    frame.render_widget(
        Paragraph::new(hints).style(style),
        Rect::new(
            area.right().saturating_sub(width),
            area.y,
            width,
            area.height,
        ),
    );
}

fn draw_approval_card(frame: &mut Frame, state: &AppState, area: Rect, palette: &UiPalette) {
    let Some(approval) = &state.pending_approval else {
        return;
    };
    let block = border_block(&state.config.theme)
        .title(Line::styled(
            format!(" ⚠ Allow {}? ", approval_display(&approval.name)),
            Style::default()
                .fg(palette.warning)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Line::styled(
            "↑↓ select · Enter confirm · 1/2/3 · y/a/n · Esc deny · PgUp/PgDn scroll",
            Style::default().fg(palette.text_muted),
        ))
        .border_style(Style::default().fg(palette.warning));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [preview, menu] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(inner);

    let lines = approval_preview(&approval.name, &approval.arguments, palette);
    let max_scroll = wrapped_rows(lines.clone(), preview.width).saturating_sub(preview.height);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((approval.scroll.min(max_scroll), 0)),
        preview,
    );

    let options = [
        "Yes, allow once".to_string(),
        format!(
            "Yes, allow {} for this session",
            terminal_text(&approval.name)
        ),
        "No, deny (Esc)".to_string(),
    ];
    let lines: Vec<Line> = options
        .into_iter()
        .enumerate()
        .map(|(index, option)| {
            let selected = index == approval.selected;
            Line::styled(
                format!(
                    "{} {}. {option}",
                    if selected { "❯" } else { " " },
                    index + 1
                ),
                if selected {
                    Style::default()
                        .fg(palette.surface)
                        .bg(palette.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette.text_primary)
                },
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), menu);
}

/// Themed bordered block shared by panels, popups, the composer and the approval card.
fn border_block(theme: &ThemeConfig) -> Block<'static> {
    match theme.border_style {
        BorderStyle::Rounded => Block::bordered().border_type(BorderType::Rounded),
        BorderStyle::Plain => Block::bordered().border_type(BorderType::Plain),
        BorderStyle::Double => Block::bordered().border_type(BorderType::Double),
        BorderStyle::Thick => Block::bordered().border_type(BorderType::Thick),
        BorderStyle::Minimal => Block::new()
            .borders(Borders::TOP)
            .border_type(BorderType::Plain),
    }
}

fn approval_display(name: &str) -> String {
    terminal_text(match name {
        "shell" => "Shell",
        "edit_file" => "Edit",
        "write_file" => "Write",
        "read_file" => "Read",
        _ => name,
    })
}

/// Maximum diff or content lines shown per side of a file preview.
const PREVIEW_LINES: usize = 8;

/// Append up to `limit` sanitized lines of `text`, each behind `prefix`, noting any remainder.
fn push_preview_block(
    out: &mut Vec<Line<'static>>,
    text: &str,
    prefix: &str,
    style: Style,
    limit: usize,
) {
    out.extend(
        text.lines()
            .take(limit)
            .map(|line| Line::styled(format!("{prefix}{}", terminal_text(line)), style)),
    );
    let hidden = text.lines().count().saturating_sub(limit);
    if hidden > 0 {
        out.push(Line::styled(format!("… {hidden} more lines"), style));
    }
}

/// `key: value` lines: strings unquoted (continuation lines indented), other JSON compact.
fn push_argument(out: &mut Vec<Line<'static>>, key: &str, value: &Value, style: Style) {
    let value = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let mut lines = value.lines();
    out.push(Line::styled(
        format!(
            "{}: {}",
            terminal_text(key),
            terminal_text(lines.next().unwrap_or(""))
        ),
        style,
    ));
    out.extend(lines.map(|line| Line::styled(format!("  {}", terminal_text(line)), style)));
}

/// Human-readable preview of a tool call's JSON arguments for the approval card.
///
/// Arguments a tool-specific layout does not consume are still listed, so nothing that
/// affects the call is silently left out. Unparsable input is shown as is.
fn approval_preview(name: &str, arguments: &str, palette: &UiPalette) -> Vec<Line<'static>> {
    let plain = Style::default().fg(palette.text_primary);
    let Ok(Value::Object(args)) = serde_json::from_str::<Value>(arguments) else {
        return arguments
            .lines()
            .map(|line| Line::styled(terminal_text(line), plain))
            .collect();
    };
    let string = |key: &str| args.get(key).and_then(Value::as_str);
    let heading = plain.add_modifier(Modifier::BOLD);
    let mut out = Vec::new();
    let consumed: &[&str] = match name {
        "shell" => match string("command") {
            Some(command) => {
                let style = Style::default().fg(palette.accent);
                out.extend(command.lines().enumerate().map(|(index, line)| {
                    let prefix = if index == 0 { "$ " } else { "  " };
                    Line::styled(format!("{prefix}{}", terminal_text(line)), style)
                }));
                &["command"]
            }
            None => &[],
        },
        "edit_file" => match (string("path"), string("old"), string("new")) {
            (Some(path), Some(old), Some(new)) => {
                out.push(Line::styled(terminal_text(path), heading));
                let removed = Style::default().fg(palette.error);
                let added = Style::default().fg(palette.success);
                push_preview_block(&mut out, old, "- ", removed, PREVIEW_LINES);
                push_preview_block(&mut out, new, "+ ", added, PREVIEW_LINES);
                &["path", "old", "new"]
            }
            _ => &[],
        },
        "write_file" => match (string("path"), string("content")) {
            (Some(path), Some(content)) => {
                out.push(Line::styled(terminal_text(path), heading));
                out.push(Line::styled(
                    format!("{} lines", content.lines().count()),
                    Style::default().fg(palette.text_muted),
                ));
                push_preview_block(&mut out, content, "", plain, PREVIEW_LINES);
                &["path", "content"]
            }
            _ => &[],
        },
        _ => &[],
    };
    for (key, value) in &args {
        if !consumed.contains(&key.as_str()) {
            push_argument(&mut out, key, value, plain);
        }
    }
    out
}

fn panel<'a>(theme: &ThemeConfig, title: impl Into<Line<'a>>, palette: &UiPalette) -> Block<'a> {
    border_block(theme)
        .title(title)
        .border_style(Style::default().fg(palette.border))
}

pub(crate) fn popup_panel<'a>(
    theme: &ThemeConfig,
    title: impl Into<Line<'a>>,
    palette: &UiPalette,
) -> Block<'a> {
    panel(theme, title, palette)
        .style(
            Style::default()
                .fg(palette.text_primary)
                .bg(palette.surface),
        )
        .border_style(Style::default().fg(palette.border_focused))
}

fn format_chord_label(spec: &str) -> &'static str {
    match spec.trim().to_ascii_lowercase().as_str() {
        "alt+enter" => "Alt+Enter",
        "shift+enter" => "Shift+Enter",
        "ctrl+enter" => "Ctrl+Enter",
        "ctrl+j" => "Ctrl+J",
        "ctrl+s" => "Ctrl+S",
        "alt+s" => "Alt+S",
        _ => "Alt+Enter",
    }
}

fn draw_activity_bar(frame: &mut Frame, state: &AppState, area: Rect, palette: &UiPalette) {
    const CAT_MOODS: [&str; 4] = [
        "(=^･ω･^=) Thinking…",
        "(=^･ｪ･^=) Purring over context…",
        "(=^‥^=) Chasing tokens…",
        "(=^･ω･^=) Sharpening claws…",
    ];
    let elapsed = state
        .agent_started_at
        .map(|t| t.elapsed())
        .unwrap_or_default();
    let spinner = theme::spinner_frame(
        state.config.theme.spinner_style,
        (elapsed.as_millis() / 100) as usize,
    );
    let mood_idx = ((elapsed.as_secs() / 3) as usize) % CAT_MOODS.len();
    let steer_label = format_chord_label(&state.config.keybindings.steer_send);

    let mut spans = Vec::new();
    if state.agent_busy {
        let status_label =
            if state.agent_status.is_empty() || state.agent_status.starts_with("Thinking") {
                CAT_MOODS[mood_idx].to_string()
            } else {
                format!("(=^･ω･^=) {}", terminal_text(&state.agent_status))
            };
        spans.push(Span::styled(
            format!(" {spinner} "),
            Style::default()
                .fg(palette.accent_glow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            status_label,
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("  {:.1}s", elapsed.as_secs_f32()),
            Style::default().fg(palette.text_muted),
        ));
        spans.push(Span::styled(
            format!("  │  Esc interrupt · Enter queue · {steer_label} steer"),
            Style::default().fg(palette.text_muted),
        ));
    }
    spans.push(Span::styled(
        format!("  {}", background_pills(state)),
        Style::default().fg(palette.accent),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_composer(frame: &mut Frame, state: &AppState, area: Rect, palette: &UiPalette) {
    let title = if state.agent_busy {
        format!(
            " Composer (working · Enter queue · {} steer) ",
            format_chord_label(&state.config.keybindings.steer_send)
        )
    } else {
        " Composer ".to_string()
    };
    let block = border_block(&state.config.theme)
        .title(title)
        .border_style(Style::default().fg(palette.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 3 || inner.height == 0 {
        return;
    }

    let marker = format!("{} ", terminal_text(&state.config.theme.prompt_symbol));
    let marker_width = Line::raw(marker.as_str()).width().max(2);
    if state.input.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    marker.clone(),
                    Style::default()
                        .fg(palette.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if state.agent_busy {
                        "Queue a follow-up, steer with shortcut, or run a /command"
                    } else {
                        "Type a message, /command, or @file"
                    },
                    Style::default().fg(palette.text_muted),
                ),
            ])),
            inner,
        );
        if state.modal == ActiveModal::None
            && state.pending_approval.is_none()
            && state.pending_secret.is_none()
        {
            frame.set_cursor_position((inner.x + marker_width as u16, inner.y));
        }
        return;
    }

    let cursor = state.cursor();
    let mut line_spans: Vec<(usize, usize)> = Vec::new();
    let mut line_start = 0usize;
    for (idx, ch) in state.input.char_indices() {
        if ch == '\n' {
            line_spans.push((line_start, idx));
            line_start = idx + 1;
        }
    }
    line_spans.push((line_start, state.input.len()));

    let cursor_line = line_spans
        .iter()
        .position(|&(s, e)| cursor >= s && cursor <= e)
        .unwrap_or(line_spans.len().saturating_sub(1));
    let visible_rows = usize::from(inner.height);
    let scroll_row = usize::from(scroll_window(cursor_line, line_spans.len(), visible_rows));

    let mut rendered = Vec::new();
    let mut cursor_cells = 0usize;
    for (row_idx, &(s, e)) in line_spans
        .iter()
        .enumerate()
        .skip(scroll_row)
        .take(visible_rows)
    {
        let slice = &state.input[s..e];
        let (view_slice, marker) = if row_idx == cursor_line {
            let rel_cursor = cursor - s;
            let mut hstart = rel_cursor;
            let mut cells = 0usize;
            for (index, symbol) in slice[..rel_cursor].grapheme_indices(true).rev() {
                let width = Line::raw(symbol).width();
                if cells + width >= usize::from(inner.width).saturating_sub(marker_width) {
                    break;
                }
                cells += width;
                hstart = index;
            }
            cursor_cells = cells;
            let marker = if hstart > 0 {
                format!("‹{}", " ".repeat(marker_width.saturating_sub(1)))
            } else if row_idx == 0 {
                marker.clone()
            } else {
                format!("·{}", " ".repeat(marker_width.saturating_sub(1)))
            };
            (&slice[hstart..], marker)
        } else {
            (
                slice,
                if row_idx == 0 {
                    marker.clone()
                } else {
                    format!("·{}", " ".repeat(marker_width.saturating_sub(1)))
                },
            )
        };
        rendered.push(Line::from(vec![
            Span::styled(
                marker,
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(view_slice, Style::default().fg(palette.text_primary)),
        ]));
    }

    frame.render_widget(Paragraph::new(rendered), inner);
    if state.modal == ActiveModal::None
        && state.pending_approval.is_none()
        && state.pending_secret.is_none()
    {
        let cy = inner.y + cursor_line.saturating_sub(scroll_row) as u16;
        frame.set_cursor_position((inner.x + marker_width as u16 + cursor_cells as u16, cy));
    }
}

fn completion_height(popup: &Completion, available: u16) -> u16 {
    (popup.suggestions.len().min(8) as u16 + 2).min(available)
}

fn draw_completion(
    frame: &mut Frame,
    theme: &ThemeConfig,
    popup: &Completion,
    area: Rect,
    palette: &UiPalette,
) {
    let height = completion_height(popup, area.height);
    if height < 3 {
        return;
    }
    let rect = Rect::new(area.x, area.bottom() - height, area.width.min(92), height);
    let kind_label = match popup.kind {
        CompletionKind::Command => "Commands",
        CompletionKind::File => "Files",
        CompletionKind::Argument => "Suggestions",
    };
    let title = format!(
        " {kind_label} ({}/{}) · ↑/↓ · Tab/Enter ",
        popup.selected + 1,
        popup.suggestions.len()
    );
    let count = usize::from(height - 2);
    let start = popup.selected.saturating_sub(count - 1);
    let lines = popup
        .suggestions
        .iter()
        .enumerate()
        .skip(start)
        .take(count)
        .map(|(index, item)| {
            let selected = index == popup.selected;
            let mut spans = vec![Span::raw(format!(
                "{} {}",
                if selected { "›" } else { " " },
                terminal_text(&item.label)
            ))];
            if !item.summary.is_empty() {
                spans.push(Span::styled(
                    format!("  {}", terminal_text(&item.summary)),
                    if selected {
                        Style::default().fg(palette.surface).bg(palette.accent)
                    } else {
                        Style::default().fg(palette.text_muted)
                    },
                ));
            }
            let style = if selected {
                Style::default()
                    .fg(palette.surface)
                    .bg(palette.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            Line::from(spans).style(style)
        })
        .collect::<Vec<_>>();

    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(lines).block(popup_panel(theme, title, palette)),
        rect,
    );
}

fn draw_toast(
    frame: &mut Frame,
    theme: &ThemeConfig,
    toast: &ToastNotification,
    area: Rect,
    palette: &UiPalette,
) {
    if area.is_empty() || area.width < 4 {
        return;
    }
    let width = area.width.min(70);
    let rect = Rect::new(area.right() - width, area.y, width, area.height.min(4));
    let style = Style::default()
        .bg(palette.recovery_bg)
        .fg(palette.text_primary);
    let title = Line::styled(
        terminal_text(&toast.title),
        Style::default()
            .fg(palette.accent_glow)
            .add_modifier(Modifier::BOLD),
    );
    let body = Line::raw(terminal_text(&toast.body));
    let joined = |title: Line<'static>, body: Line<'static>| {
        let mut spans = title.spans;
        spans.push(Span::raw("  "));
        spans.extend(body.spans);
        Line::from(spans)
    };
    frame.render_widget(Clear, rect);
    // Too short for a box (header or status bar): one unframed line.
    if rect.height < 3 {
        frame.render_widget(Paragraph::new(joined(title, body)).style(style), rect);
        return;
    }
    let block = panel(theme, " Esc dismiss ", palette)
        .style(style)
        .border_style(Style::default().fg(palette.accent));
    let lines = if rect.height >= 4 {
        vec![title, body]
    } else {
        vec![joined(title, body)]
    };
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

fn draw_secret_prompt(
    frame: &mut Frame,
    theme: &ThemeConfig,
    prompt: &PendingSecretPrompt,
    palette: &UiPalette,
) {
    let area = centered(86, 17, frame.area());
    frame.render_widget(Clear, area);
    let block = popup_panel(
        theme,
        " Secret Request (hidden from agent) · Enter approve · Esc decline ",
        palette,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let env_var = meh_core::secret_env_var(&prompt.name, prompt.delivery);
    let masked = if prompt.use_stored && prompt.value.is_empty() && prompt.has_stored_persistent {
        "[using stored persistent secret — type to overwrite]".to_string()
    } else {
        crate::text_input::masked(&prompt.value)
    };

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Name:     ", Style::default().fg(palette.text_muted)),
            Span::styled(
                terminal_text(&prompt.name),
                Style::default()
                    .fg(palette.accent_glow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  →  ${env_var}"),
                Style::default().fg(palette.accent_soft),
            ),
        ]),
        Line::from(vec![
            Span::styled("Reason:   ", Style::default().fg(palette.text_muted)),
            Span::raw(terminal_text(&prompt.prompt)),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled("› Value:  ", Style::default().fg(palette.accent_glow)),
            Span::styled(masked, Style::default().fg(palette.text_primary)),
        ]),
        Line::from(vec![
            Span::styled("  Scope:  ", Style::default().fg(palette.text_muted)),
            Span::styled(
                prompt.scope.label(),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  (Tab to cycle)", Style::default().fg(palette.text_muted)),
        ]),
        Line::from(vec![
            Span::styled("  Mode:   ", Style::default().fg(palette.text_muted)),
            Span::styled(
                match prompt.delivery {
                    meh_core::SecretDelivery::Env => "env var (MEH_SECRET_*)",
                    meh_core::SecretDelivery::File => "0600 temp file (MEH_SECRET_FILE_*)",
                },
                Style::default().fg(palette.accent_soft),
            ),
            Span::styled(
                "  (F2 / Ctrl+D to toggle)",
                Style::default().fg(palette.text_muted),
            ),
        ]),
        Line::raw(""),
        Line::styled(
            "The secret value is injected only into shell commands and redacted from output.",
            Style::default().fg(palette.text_muted),
        ),
    ];
    if prompt.has_stored_persistent {
        lines.push(Line::styled(
            "Stored credential found in vault · Ctrl+U toggle reuse · Enter approves · Esc declines",
            Style::default().fg(palette.success),
        ));
    } else {
        lines.push(Line::styled(
            "Enter approves · Tab changes scope · F2/Ctrl+D toggles env/file · Esc declines",
            Style::default().fg(palette.text_muted),
        ));
    }
    if let Some(error) = &prompt.error {
        lines.push(Line::styled(
            terminal_text(error),
            Style::default().fg(palette.error),
        ));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_modal(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    match state.modal {
        ActiveModal::None => {}
        ActiveModal::Config => crate::config_modal::draw(frame, state, palette),
        ActiveModal::ThemeSlider => draw_theme_modal(frame, state),
        ActiveModal::Agents => crate::agents_modal::draw(frame, state, palette),
        ActiveModal::Shells => crate::shells_modal::draw(frame, state, palette),
        ActiveModal::Connect => crate::connect_view::draw(frame, state, palette),
        ActiveModal::Models => draw_models_modal(frame, state, palette),
        ActiveModal::Permissions => draw_permissions_modal(frame, state, palette),
        ActiveModal::Secrets => draw_secrets_modal(frame, state, palette),
        ActiveModal::Help => draw_help_modal(frame, state, palette),
        ActiveModal::Providers
        | ActiveModal::Login
        | ActiveModal::Usage
        | ActiveModal::History
        | ActiveModal::Sessions => draw_dashboard(frame, state, palette),
    }
}

fn draw_models_modal(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    let max_w = frame.area().width.saturating_sub(2).clamp(20, 112);
    let max_h = frame.area().height.saturating_sub(2).clamp(10, 28);
    let area = centered(max_w, max_h, frame.area());
    frame.render_widget(Clear, area);

    let rows = model_picker_rows(state);
    let selectable = selectable_model_indices(&rows);
    let selected_idx = state
        .dashboard
        .model_picker_index
        .min(selectable.len().saturating_sub(1));
    let selected_row_idx = selectable.get(selected_idx).copied();

    let title = format!(
        " Models (/model · {}/{}) · ↑/↓ select · type filter · Enter switch · Esc ",
        if selectable.is_empty() {
            0
        } else {
            selected_idx + 1
        },
        selectable.len()
    );
    let block = popup_panel(&state.config.theme, title, palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [filter_area, body_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);

    let filter_text = if state.dashboard.model_filter.is_empty() {
        Line::from(vec![
            Span::styled(" Filter: ", Style::default().fg(palette.accent)),
            Span::styled(
                "(type to search provider:model, name, or capability)",
                Style::default().fg(palette.text_muted),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Filter: ", Style::default().fg(palette.accent)),
            Span::styled(
                terminal_text(&state.dashboard.model_filter),
                Style::default()
                    .fg(palette.accent_glow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  (Esc clears filter)",
                Style::default().fg(palette.text_muted),
            ),
        ])
    };
    frame.render_widget(Paragraph::new(filter_text), filter_area);

    let stacked = body_area.width < 76;
    let [list_area, detail_area] = if stacked {
        Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(body_area)
    } else {
        Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .areas(body_area)
    };

    // Left / top pane: categorized model list with auto-follow scrolling.
    let list_block = panel(&state.config.theme, " Providers & Models ", palette);
    let list_inner = list_block.inner(list_area);
    let mut rendered_lines: Vec<Line> = Vec::with_capacity(rows.len());
    for (row_idx, row) in rows.iter().enumerate() {
        match row {
            ModelPickerRow::Category {
                provider_id,
                display_name,
                kind_label,
                status,
                enabled,
                model_count,
            } => {
                let header_style = if *enabled {
                    Style::default()
                        .fg(palette.accent_soft)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette.text_muted)
                };
                rendered_lines.push(Line::from(vec![
                    Span::styled(format!("▾ {}", terminal_text(provider_id)), header_style),
                    Span::styled(
                        format!(
                            " ({} · {} · {status} · {model_count})",
                            terminal_text(display_name),
                            kind_label
                        ),
                        Style::default().fg(palette.text_muted),
                    ),
                ]));
            }
            ModelPickerRow::Model {
                provider_id,
                provider_enabled,
                model,
                is_active,
                ..
            } => {
                let is_selected = selected_row_idx == Some(row_idx);
                let marker = if is_selected { "›" } else { " " };
                let active_dot = if *is_active { "● " } else { "  " };
                let price_tag = model.pricing.map(|p| p.compact_label()).unwrap_or_default();
                let ctx_tag = model
                    .context_window
                    .map(format_context_window)
                    .unwrap_or_default();
                let mut suffix = String::new();
                if !price_tag.is_empty() {
                    suffix.push_str(&format!("  {price_tag}"));
                }
                if !ctx_tag.is_empty() {
                    suffix.push_str(&format!(" · {ctx_tag}"));
                }
                let model_ref = format_model_ref(provider_id, &model.id);
                let style = if is_selected {
                    Style::default()
                        .fg(palette.surface)
                        .bg(palette.accent)
                        .add_modifier(Modifier::BOLD)
                } else if !provider_enabled {
                    Style::default().fg(palette.text_muted)
                } else if *is_active {
                    Style::default()
                        .fg(palette.accent_glow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette.text_primary)
                };
                rendered_lines.push(
                    Line::from(vec![
                        Span::raw(format!(
                            " {marker} {active_dot}{}",
                            terminal_text(&model_ref)
                        )),
                        Span::styled(
                            suffix,
                            if is_selected {
                                Style::default().fg(palette.surface).bg(palette.accent)
                            } else {
                                Style::default().fg(palette.text_muted)
                            },
                        ),
                    ])
                    .style(style),
                );
            }
        }
    }

    if rendered_lines.is_empty() {
        if state.config.providers.is_empty() {
            rendered_lines.push(Line::styled(
                " No providers configured. Run /login first.",
                Style::default().fg(palette.text_muted),
            ));
        } else {
            rendered_lines.push(Line::styled(
                " No models match the current filter.",
                Style::default().fg(palette.text_muted),
            ));
        }
    }

    // Keep the selected row visible; if the row right above is its category header, nudge up by 1
    // when scrolled near the top of a category so the provider header stays visible.
    let visible = usize::from(list_inner.height);
    let mut scroll = scroll_window(selected_row_idx.unwrap_or(0), rendered_lines.len(), visible);
    if let Some(sel) = selected_row_idx {
        if sel > 0
            && matches!(rows.get(sel - 1), Some(ModelPickerRow::Category { .. }))
            && usize::from(scroll) == sel
        {
            scroll = scroll.saturating_sub(1);
        }
    }

    frame.render_widget(
        Paragraph::new(rendered_lines)
            .block(list_block)
            .scroll((scroll, 0)),
        list_area,
    );

    // Right / bottom pane: selected model pricing & capability details.
    let mut details = Vec::new();
    if let Some(ModelPickerRow::Model {
        provider_id,
        provider_kind,
        provider_enabled,
        model,
        is_active,
    }) = selected_row_idx.and_then(|idx| rows.get(idx))
    {
        let model_ref = format_model_ref(provider_id, &model.id);
        details.push(Line::styled(
            terminal_text(&model_ref),
            Style::default()
                .fg(palette.accent_glow)
                .add_modifier(Modifier::BOLD),
        ));
        if let Some(name) = &model.display_name {
            details.push(Line::raw(terminal_text(name)));
        }
        details.push(Line::styled(
            format!(
                "Provider: {} ({}){}",
                terminal_text(provider_id),
                provider_kind.label(),
                if *is_active {
                    " · Active"
                } else if !provider_enabled {
                    " · Disabled"
                } else {
                    ""
                }
            ),
            Style::default().fg(palette.text_muted),
        ));
        details.push(Line::raw(""));
        if let Some(pricing) = model.pricing {
            details.push(Line::styled(
                "API Pricing (per 1M tokens):",
                Style::default()
                    .fg(palette.accent_soft)
                    .add_modifier(Modifier::BOLD),
            ));
            details.push(Line::raw(format!(
                "  Input:  {}   Output: {}",
                format_usd_rate(pricing.input_per_million_usd),
                format_usd_rate(pricing.output_per_million_usd)
            )));
            if pricing.cache_read_per_million_usd.is_some()
                || pricing.cache_write_per_million_usd.is_some()
            {
                let mut parts = Vec::new();
                if let Some(r) = pricing.cache_read_per_million_usd {
                    parts.push(format!("Read {}", format_usd_rate(r)));
                }
                if let Some(w) = pricing.cache_write_per_million_usd {
                    parts.push(format!("Write {}", format_usd_rate(w)));
                }
                details.push(Line::styled(
                    format!("  Cache:  {}", parts.join(" · ")),
                    Style::default().fg(palette.text_muted),
                ));
            }
            if is_plan_covered_kind(*provider_kind) {
                details.push(Line::styled(
                    "  Billing: Plan-covered (reference API rates)",
                    Style::default().fg(palette.success),
                ));
            }
        } else {
            details.push(Line::styled(
                "API Pricing: not in catalog (custom model)",
                Style::default().fg(palette.text_muted),
            ));
        }

        if let Some(ctx) = model.context_window {
            details.push(Line::raw(format!(
                "Context:  {} tokens",
                format_context_window(ctx)
            )));
        }
        let mut caps = Vec::new();
        if model.supports_tools {
            caps.push("Tools");
        }
        if model.supports_vision {
            caps.push("Vision");
        }
        if model.supports_reasoning {
            caps.push("Reasoning");
        }
        if !caps.is_empty() {
            details.push(Line::raw(format!("Features: {}", caps.join(" · "))));
        }
        if let Some(summary) = &model.summary {
            details.push(Line::raw(""));
            details.push(Line::styled(
                terminal_text(summary),
                Style::default().fg(palette.text_muted),
            ));
        }
    } else {
        details.push(Line::styled(
            "Select a model to view pricing, context window, and capabilities.",
            Style::default().fg(palette.text_muted),
        ));
    }

    if let Some(err) = &state.dashboard.model_picker_error {
        details.push(Line::raw(""));
        details.push(Line::styled(
            terminal_text(err),
            Style::default().fg(palette.error),
        ));
    }

    frame.render_widget(
        Paragraph::new(details)
            .block(panel(&state.config.theme, " Model Info ", palette))
            .wrap(Wrap { trim: false }),
        detail_area,
    );
}

fn draw_permissions_modal(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    let max_w = frame.area().width.saturating_sub(2).clamp(24, 96);
    let max_h = frame.area().height.saturating_sub(2).clamp(12, 24);
    let area = centered(max_w, max_h, frame.area());
    frame.render_widget(Clear, area);

    let d = &state.dashboard;
    let draft = &d.permissions_draft;
    let overrides = draft.override_count();
    let block = popup_panel(&state.config.theme, " Permissions (/permissions) ", palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [tabs_area, body_area, footer_area] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(0),
        Constraint::Length(2),
    ])
    .areas(inner);

    let adv_label = if overrides == 0 {
        "Advanced".to_string()
    } else {
        format!("Advanced ({overrides})")
    };
    let tab_line = if d.permissions_tab == 0 {
        Line::from(vec![
            Span::styled(
                " [Standard] ",
                Style::default()
                    .fg(palette.surface)
                    .bg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("   "),
            Span::styled(
                format!(" {adv_label} "),
                Style::default().fg(palette.text_muted),
            ),
            Span::styled("   (←/→ or Tab)", Style::default().fg(palette.text_muted)),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Standard ", Style::default().fg(palette.text_muted)),
            Span::raw("   "),
            Span::styled(
                format!(" [{adv_label}] "),
                Style::default()
                    .fg(palette.surface)
                    .bg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   (←/→ or Tab)", Style::default().fg(palette.text_muted)),
        ])
    };
    frame.render_widget(Paragraph::new(tab_line), tabs_area);

    if d.permissions_tab == 0 {
        let mut lines = Vec::new();
        let mut selected_line = 0usize;
        for (idx, mode) in PermissionMode::ALL.iter().enumerate() {
            let selected = idx == d.permissions_mode_cursor;
            if selected {
                selected_line = lines.len();
            }
            let marker = if selected { "›" } else { " " };
            let radio = if *mode == draft.mode { "●" } else { "○" };
            lines.push(Line::styled(
                format!("{marker} {radio} [{}] {}", idx + 1, mode.display_name()),
                if selected {
                    Style::default()
                        .fg(palette.accent_glow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette.text_primary)
                },
            ));
            lines.push(Line::styled(
                format!("      {}", mode.description()),
                Style::default().fg(palette.text_muted),
            ));
            lines.push(Line::styled(
                format!("      {}", mode.summary()),
                Style::default().fg(palette.accent_soft),
            ));
            lines.push(Line::raw(""));
        }
        let scroll = scroll_window(selected_line, lines.len(), usize::from(body_area.height));
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            body_area,
        );
        let hint = if overrides > 0 {
            format!(
                "↑/↓ or 1-3 select · ←/→ or Tab Advanced ({overrides} custom rules) · Enter apply & close · Esc cancel"
            )
        } else {
            "↑/↓ or 1-3 select · ←/→ or Tab Advanced per-tool rules · Enter apply & close · Esc cancel"
                .into()
        };
        frame.render_widget(
            Paragraph::new(hint)
                .style(Style::default().fg(palette.text_muted))
                .wrap(Wrap { trim: false }),
            footer_area,
        );
    } else {
        let [banner_area, tools_area] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(body_area);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("Base mode: ", Style::default().fg(palette.text_muted)),
                Span::styled(
                    draft.mode.display_name(),
                    Style::default()
                        .fg(palette.accent_glow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if d.permissions_editing_tool.is_some() {
                        "  — editing selected tool rule"
                    } else {
                        "  — select a tool and press Enter to edit"
                    },
                    Style::default().fg(palette.text_muted),
                ),
            ])),
            banner_area,
        );

        let all_overrides = [
            ToolPermissionOverride::Inherit,
            ToolPermissionOverride::Allow,
            ToolPermissionOverride::Ask,
            ToolPermissionOverride::Deny,
        ];
        let mut lines = Vec::new();
        for (idx, tool) in MANAGED_TOOLS.iter().enumerate() {
            let selected = idx == d.permissions_tool_cursor;
            let base = PermissionPolicy::base_decision_for_key(draft.mode, tool.key);
            if selected {
                if let Some(editing) = d.permissions_editing_tool {
                    let effective = editing.resolve(base);
                    let decision_color = match effective {
                        PermissionDecision::Allow => palette.success,
                        PermissionDecision::Ask => palette.warning,
                        PermissionDecision::Deny => palette.error,
                    };
                    let mut spans = vec![Span::styled(
                        format!("✎ {:<20} ", tool.display_name),
                        Style::default()
                            .fg(palette.accent_glow)
                            .add_modifier(Modifier::BOLD),
                    )];
                    for choice in all_overrides {
                        let chosen = choice == editing;
                        let style = if chosen {
                            Style::default()
                                .fg(palette.surface)
                                .bg(palette.accent)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(palette.text_muted)
                        };
                        spans.push(Span::styled(format!(" {} ", choice.label()), style));
                        spans.push(Span::raw(" "));
                    }
                    spans.push(Span::styled(
                        format!("→ {}", effective.label()),
                        Style::default()
                            .fg(decision_color)
                            .add_modifier(Modifier::BOLD),
                    ));
                    lines.push(Line::from(spans));
                    continue;
                }
            }

            let ovr = draft.override_for_key(tool.key);
            let effective = ovr.resolve(base);
            let decision_color = match effective {
                PermissionDecision::Allow => palette.success,
                PermissionDecision::Ask => palette.warning,
                PermissionDecision::Deny => palette.error,
            };
            let override_style = if ovr == ToolPermissionOverride::Inherit {
                Style::default().fg(palette.text_muted)
            } else {
                Style::default()
                    .fg(decision_color)
                    .add_modifier(Modifier::BOLD)
            };
            let name_style = if selected {
                Style::default()
                    .fg(palette.accent_glow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "{} {:<20} ",
                        if selected { "›" } else { " " },
                        tool.display_name
                    ),
                    name_style,
                ),
                Span::styled(format!("[{:<7}]", ovr.label()), override_style),
                Span::styled(
                    format!("  effective: {:<5}", effective.label()),
                    Style::default().fg(decision_color),
                ),
                Span::styled(
                    format!("  (base: {})", base.label()),
                    Style::default().fg(palette.text_muted),
                ),
            ]));
        }
        let scroll = scroll_window(
            d.permissions_tool_cursor,
            lines.len(),
            usize::from(tools_area.height),
        );
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), tools_area);

        let selected_desc = MANAGED_TOOLS
            .get(d.permissions_tool_cursor)
            .map(|t| t.description)
            .unwrap_or("");
        let hint = if d.permissions_editing_tool.is_some() {
            "←/→ or ↑/↓ pick (Inherit / Allow / Ask / Deny) · Enter save rule · Esc discard edit"
        } else {
            "←/→ or Tab switch tab · ↑/↓ select tool · Enter edit rule · r reset all · Esc close"
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(selected_desc, Style::default().fg(palette.accent_soft)),
                Line::styled(hint, Style::default().fg(palette.text_muted)),
            ]),
            footer_area,
        );
    }
}

fn draw_secrets_modal(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    let max_w = frame.area().width.saturating_sub(2).clamp(24, 96);
    let max_h = frame.area().height.saturating_sub(2).clamp(12, 22);
    let area = centered(max_w, max_h, frame.area());
    frame.render_widget(Clear, area);

    let d = &state.dashboard;
    if let Some(form) = &d.secret_form {
        let fields = [
            ("Name (e.g. sudo_password)", terminal_text(&form.name)),
            (
                "Secret value (hidden)",
                crate::text_input::masked(&form.value),
            ),
            ("Scope (←/→)", form.scope.label().to_string()),
            (
                "Delivery (←/→)",
                match form.delivery {
                    meh_core::SecretDelivery::Env => "env (MEH_SECRET_*)".to_string(),
                    meh_core::SecretDelivery::File => {
                        "file (0600 temp file, MEH_SECRET_FILE_*)".to_string()
                    }
                },
            ),
            ("Note (optional)", terminal_text(&form.prompt)),
        ];
        let mut lines: Vec<Line> = fields
            .into_iter()
            .enumerate()
            .map(|(idx, (label, val))| {
                Line::styled(
                    format!(
                        "{} {label}: {val}",
                        if idx == d.secret_field { "›" } else { " " }
                    ),
                    if idx == d.secret_field {
                        Style::default()
                            .fg(palette.accent_glow)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(palette.text_primary)
                    },
                )
            })
            .collect();
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "↑/↓ Tab field · ←/→ Scope/Delivery · Ctrl+V paste · Ctrl+U clear · Enter save · Esc back",
            Style::default().fg(palette.text_muted),
        ));
        if let Some(err) = &d.secret_error {
            lines.push(Line::styled(
                terminal_text(err),
                Style::default().fg(palette.error),
            ));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .block(popup_panel(
                    &state.config.theme,
                    " Add Secret (/secrets) ",
                    palette,
                ))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    let block = popup_panel(
        &state.config.theme,
        " Secrets Vault (/secrets) · a add · d delete · r refresh · Esc close ",
        palette,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [intro_area, list_area, footer_area] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(Line::styled(
            "Secrets are injected into shell commands only; values are never revealed to agents or logs.",
            Style::default().fg(palette.text_muted),
        ))
        .wrap(Wrap { trim: false }),
        intro_area,
    );

    let mut lines = Vec::new();
    if d.secrets.is_empty() {
        lines.push(Line::styled(
            "No active or persistent secrets. Press 'a' to add one, or let an agent call request_secret.",
            Style::default().fg(palette.text_muted),
        ));
    } else {
        for (idx, s) in d.secrets.iter().enumerate() {
            let selected = idx == d.selected_secret;
            let state_tag = if s.active_in_session {
                "active"
            } else {
                "stored"
            };
            lines.push(Line::styled(
                format!(
                    "{} {:<18} ${:<28} [{} · {} · {}]",
                    if selected { "›" } else { " " },
                    terminal_text(&s.name),
                    terminal_text(&s.env_var),
                    s.scope.short_label(),
                    s.delivery.label(),
                    state_tag
                ),
                if selected {
                    Style::default()
                        .fg(palette.accent_glow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette.text_primary)
                },
            ));
        }
    }
    let scroll = scroll_window(
        d.selected_secret,
        lines.len(),
        usize::from(list_area.height),
    );
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), list_area);
    let footer_line = if d.confirm_delete_secret {
        let name = d
            .secrets
            .get(d.selected_secret)
            .map(|s| terminal_text(&s.name))
            .unwrap_or_default();
        Line::styled(
            format!("Delete secret '{name}'? Enter confirms · Esc cancels"),
            Style::default()
                .fg(palette.warning)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Line::styled(
            "↑/↓ select · a add · d delete · r refresh · Esc close",
            Style::default().fg(palette.text_muted),
        )
    };
    frame.render_widget(Paragraph::new(footer_line), footer_area);
}

fn draw_help_modal(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    let max_w = frame.area().width.saturating_sub(2).clamp(24, 92);
    let max_h = frame.area().height.saturating_sub(2).clamp(10, 24);
    let area = centered(max_w, max_h, frame.area());
    frame.render_widget(Clear, area);

    let selected = state
        .dashboard
        .help_selected
        .min(commands::BUILTIN_COMMANDS.len().saturating_sub(1));
    let title = format!(
        " Slash Commands (/help · {}/{}) · ↑/↓ select · Enter run · Esc ",
        selected + 1,
        commands::BUILTIN_COMMANDS.len()
    );
    let block = popup_panel(&state.config.theme, title, palette);
    let inner = block.inner(area);
    let lines: Vec<Line> = commands::BUILTIN_COMMANDS
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let is_selected = idx == selected;
            Line::styled(
                format!(
                    "{} {:<14} {}",
                    if is_selected { "›" } else { " " },
                    c.name,
                    c.summary
                ),
                if is_selected {
                    Style::default()
                        .fg(palette.surface)
                        .bg(palette.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette.text_primary)
                },
            )
        })
        .collect();
    let scroll = scroll_window(selected, lines.len(), usize::from(inner.height));
    frame.render_widget(Paragraph::new(lines).block(block).scroll((scroll, 0)), area);
}

fn draw_theme_modal(frame: &mut Frame, state: &AppState) {
    crate::theme_modal::draw(frame, state);
}

pub(crate) fn centered(width: u16, height: u16, area: Rect) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

fn draw_dashboard(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    let area = centered(
        frame.area().width.saturating_sub(2).clamp(24, 104),
        frame.area().height.saturating_sub(2).clamp(10, 24),
        frame.area(),
    );
    frame.render_widget(Clear, area);
    let d = &state.dashboard;
    match state.modal {
        ActiveModal::Providers => {
            let block = popup_panel(
                &state.config.theme,
                " Providers · ←/→ or Tab pane · ↑/↓ navigate · Enter select · Esc back ",
                palette,
            );
            let inner = block.inner(area);
            frame.render_widget(block, area);
            let [left, right] = if inner.width < 72 {
                Layout::vertical([Constraint::Percentage(42), Constraint::Percentage(58)])
                    .areas(inner)
            } else {
                Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
                    .areas(inner)
            };

            let left_block = panel(&state.config.theme, " Providers ", palette).border_style(
                Style::default().fg(if !d.providers_focus_models {
                    palette.border_focused
                } else {
                    palette.border
                }),
            );
            let left_inner = left_block.inner(left);
            let lines: Vec<Line> = state
                .config
                .providers
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let status = provider_status_label(d, p);
                    Line::styled(
                        format!(
                            "{} {} · {} · {}",
                            if i == d.selected_provider { "›" } else { " " },
                            terminal_text(&p.display_name),
                            status,
                            p.kind.label()
                        ),
                        if i == d.selected_provider {
                            Style::default()
                                .fg(palette.accent_glow)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(palette.text_primary)
                        },
                    )
                })
                .collect();
            let left_scroll = scroll_window(
                d.selected_provider,
                lines.len(),
                usize::from(left_inner.height),
            );
            frame.render_widget(
                Paragraph::new(lines)
                    .block(left_block)
                    .scroll((left_scroll, 0)),
                left,
            );

            let right_block = panel(&state.config.theme, " Details & Models ", palette)
                .border_style(Style::default().fg(if d.providers_focus_models {
                    palette.border_focused
                } else {
                    palette.border
                }));
            let right_inner = right_block.inner(right);
            frame.render_widget(right_block, right);

            if let Some(p) = state.config.providers.get(d.selected_provider) {
                let models = catalog_models_for_provider(p, d.models.get(&p.id).map(Vec::as_slice));
                let [meta_area, models_area] =
                    Layout::vertical([Constraint::Length(3), Constraint::Min(0)])
                        .areas(right_inner);
                let meta = vec![
                    Line::raw(format!(
                        "ID: {} · Auth: {:?} · Status: {}",
                        terminal_text(&p.id),
                        p.auth_method,
                        provider_status_label(d, p)
                    )),
                    Line::styled(
                        format!(
                            "Models ({}/{} · {}):",
                            if models.is_empty() {
                                0
                            } else {
                                d.selected_model.min(models.len() - 1) + 1
                            },
                            models.len(),
                            if d.providers_focus_models {
                                "↑/↓ choose · Enter confirm · Esc back"
                            } else {
                                "→ or Enter to choose model"
                            }
                        ),
                        Style::default().fg(palette.accent_soft),
                    ),
                ];
                frame.render_widget(Paragraph::new(meta), meta_area);

                let selected_model = d.selected_model.min(models.len().saturating_sub(1));
                let model_lines: Vec<Line> = models
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let price = m
                            .pricing
                            .map(|pr| format!("  {}", pr.compact_label()))
                            .unwrap_or_default();
                        let ctx = m
                            .context_window
                            .map(|c| format!(" · {}", format_context_window(c)))
                            .unwrap_or_default();
                        let model_ref = format_model_ref(&p.id, &m.id);
                        Line::styled(
                            format!(
                                "{} {}{price}{ctx}",
                                if i == selected_model && d.providers_focus_models {
                                    "›"
                                } else {
                                    " "
                                },
                                terminal_text(&model_ref)
                            ),
                            if i == selected_model && d.providers_focus_models {
                                Style::default()
                                    .fg(palette.surface)
                                    .bg(palette.accent)
                                    .add_modifier(Modifier::BOLD)
                            } else if i == selected_model {
                                Style::default().fg(palette.accent_glow)
                            } else {
                                Style::default().fg(palette.text_primary)
                            },
                        )
                    })
                    .collect();
                let model_scroll = scroll_window(
                    selected_model,
                    model_lines.len(),
                    usize::from(models_area.height),
                );
                frame.render_widget(
                    Paragraph::new(model_lines).scroll((model_scroll, 0)),
                    models_area,
                );
            } else {
                frame.render_widget(
                    Paragraph::new("No providers configured. Use /login."),
                    right_inner,
                );
            }
            if let Some(form) = &d.provider_edit_form {
                let rows = [
                    (&form.display_name, "Display name"),
                    (&form.base_url, "Base URL"),
                    (&form.default_model, "Default model"),
                ];
                let lines: Vec<Line> = rows
                    .iter()
                    .enumerate()
                    .map(|(i, (value, label))| {
                        Line::styled(
                            format!(
                                "{}: {}{}",
                                label,
                                terminal_text(value),
                                if i == form.field { "▏" } else { "" }
                            ),
                            Style::default().fg(if i == form.field {
                                palette.accent_glow
                            } else {
                                palette.text_primary
                            }),
                        )
                    })
                    .collect();
                let overlay = Rect {
                    x: right.x.saturating_add(1),
                    y: right.y.saturating_add(1),
                    width: right.width.saturating_sub(2),
                    height: 5.min(right.height),
                };
                frame.render_widget(Clear, overlay);
                frame.render_widget(
                    Paragraph::new(lines).block(panel(
                        &state.config.theme,
                        " Edit provider · Enter save · Esc cancel ",
                        palette,
                    )),
                    overlay,
                );
            }
            if d.confirm_delete_provider {
                let id = state
                    .config
                    .providers
                    .get(d.selected_provider)
                    .map(|p| p.id.as_str())
                    .unwrap_or("");
                let overlay = Rect {
                    x: right.x.saturating_add(1),
                    y: right.y.saturating_add(1),
                    width: right.width.saturating_sub(2),
                    height: 1,
                };
                frame.render_widget(Clear, overlay);
                frame.render_widget(
                    Paragraph::new(format!(
                        "Delete provider {id}? d/Enter confirm · Esc cancel"
                    ))
                    .style(Style::default().fg(palette.accent_glow)),
                    overlay,
                );
            }
            if let Some(error) = &d.providers_error {
                let overlay = Rect {
                    x: left.x.saturating_add(1),
                    y: left.bottom().saturating_sub(2),
                    width: left.width.saturating_sub(2),
                    height: 1,
                };
                frame.render_widget(
                    Paragraph::new(terminal_text(error)).style(Style::default().fg(palette.error)),
                    overlay,
                );
            }
            if !d.providers_focus_models
                && d.provider_edit_form.is_none()
                && !d.confirm_delete_provider
            {
                let footer = Rect {
                    x: left.x.saturating_add(1),
                    y: left.bottom().saturating_sub(1),
                    width: left.width.saturating_sub(2),
                    height: 1,
                };
                frame.render_widget(
                    Paragraph::new("e edit · t toggle · d delete · a add")
                        .style(Style::default().fg(palette.accent_soft)),
                    footer,
                );
            }
        }
        ActiveModal::Login => {
            if let Some(form) = &d.login_form {
                let endpoint_label = if form.template == 7 {
                    "Agent command"
                } else if matches!(form.template, 2 | 4 | 8) {
                    "Command (optional for Claude/Codex)"
                } else if form.template == 6 {
                    "Base URL (optional, default Gemini OpenAI-compatible endpoint)"
                } else {
                    "Base URL (optional)"
                };
                let model_hint = login_model_suggestion(form.template, &form.model);
                let model_display = match (&form.model.is_empty(), &model_hint) {
                    (_, Some(hint)) if d.login_field == 2 => {
                        format!(
                            "{}  (→ accept: {})",
                            terminal_text(&form.model),
                            terminal_text(hint)
                        )
                    }
                    _ => terminal_text(&form.model),
                };
                let mut fields = vec![
                    ("Provider ID", terminal_text(&form.id)),
                    (endpoint_label, terminal_text(&form.endpoint)),
                    ("Default model", model_display),
                ];
                if matches!(form.template, 0 | 1 | 5 | 6) {
                    fields.push((
                        "API key (optional)",
                        crate::text_input::masked(&form.secret),
                    ));
                }
                let mut lines: Vec<Line> = fields
                    .into_iter()
                    .enumerate()
                    .map(|(i, (label, value))| {
                        Line::styled(
                            format!(
                                "{} {label}: {value}",
                                if i == d.login_field { "›" } else { " " }
                            ),
                            if i == d.login_field {
                                Style::default().fg(palette.accent_glow)
                            } else {
                                Style::default().fg(palette.text_primary)
                            },
                        )
                    })
                    .collect();
                lines.push(Line::raw(""));
                lines.push(Line::raw(if d.login_pending {
                    "Saving and probing…"
                } else {
                    "↑/↓ Tab field · → complete model · Ctrl+V paste · Ctrl+U clear · Enter save · Esc back"
                }));
                if let Some(error) = &d.login_error {
                    lines.push(Line::styled(
                        terminal_text(error),
                        Style::default().fg(palette.error),
                    ));
                }
                let block =
                    popup_panel(&state.config.theme, " Login · Provider settings ", palette);
                let inner_h = usize::from(block.inner(area).height);
                let scroll = scroll_window(d.login_field, lines.len(), inner_h);
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(block)
                        .wrap(Wrap { trim: false })
                        .scroll((scroll, 0)),
                    area,
                );
                return;
            }
            let block = popup_panel(
                &state.config.theme,
                " Login · Select provider template ",
                palette,
            );
            let inner_h = usize::from(block.inner(area).height);
            let header = local_cli_status_lines(d.cli_availability, palette);
            let header_len = header.len();
            let lines: Vec<Line> = header
                .into_iter()
                .chain(TEMPLATES.iter().enumerate().map(|(i, t)| {
                    Line::styled(
                        format!("{} {t}", if i == d.login_template { "›" } else { " " }),
                        if i == d.login_template {
                            Style::default()
                                .fg(palette.accent_glow)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(palette.text_primary)
                        },
                    )
                }))
                .chain([
                    Line::raw(""),
                    Line::raw("Enter: start selected setup · Esc: cancel"),
                ])
                .collect();
            let scroll = scroll_window(header_len + d.login_template, lines.len(), inner_h);
            frame.render_widget(Paragraph::new(lines).block(block).scroll((scroll, 0)), area);
        }
        ActiveModal::Usage => {
            let block = popup_panel(&state.config.theme, " Usage ", palette);
            let inner_h = usize::from(block.inner(area).height);
            let mut lines = vec![Line::styled(
                if d.usage_tab == 0 {
                    "[Quotas & Tickets]   Reset Event Log"
                } else {
                    " Quotas & Tickets   [Reset Event Log]"
                },
                Style::default().fg(palette.accent_glow),
            )];
            let mut focus_line = 0usize;
            if d.usage_tab == 0 {
                let now = time::OffsetDateTime::now_utc().unix_timestamp();
                // Every enabled provider, plus any provider that still has a cached snapshot,
                // so a provider never silently disappears from `/usage`.
                let mut providers: Vec<(String, Option<&'static str>)> = state
                    .config
                    .providers
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| (p.id.clone(), Some(p.kind.label())))
                    .collect();
                for u in &d.usage {
                    if !providers.iter().any(|(id, _)| *id == u.provider_id) {
                        providers.push((u.provider_id.clone(), None));
                    }
                }
                providers.sort_by_key(|(id, _)| {
                    (
                        !d.usage
                            .iter()
                            .any(|u| u.provider_id == *id && !u.windows.is_empty()),
                        id.to_lowercase(),
                    )
                });
                let offset = meh_providers::local_time::local_utc_offset_secs();
                let bar_width = usize::from(area.width.saturating_sub(52)).clamp(18, 26);
                let muted = Style::default().fg(palette.text_muted);
                for (id, kind_label) in &providers {
                    let usage = d.usage.iter().find(|u| u.provider_id == *id);
                    let meta = d.usage_meta.get(id);
                    let (status, color) = match d.statuses.get(id) {
                        Some(meh_core::ProviderStatus::Ready) => ("Ready", palette.success),
                        Some(meh_core::ProviderStatus::RateLimited { .. }) => {
                            ("Rate Limited", palette.warning)
                        }
                        Some(meh_core::ProviderStatus::AuthExpired { .. }) => {
                            ("Auth Expired", palette.error)
                        }
                        Some(meh_core::ProviderStatus::Disabled) => {
                            ("Disabled", palette.text_muted)
                        }
                        Some(meh_core::ProviderStatus::Offline { .. }) => {
                            ("Offline", palette.error)
                        }
                        None => ("Checking…", palette.text_muted),
                    };
                    lines.push(Line::default());
                    lines.push(Line::from(vec![
                        Span::styled(
                            terminal_text(id),
                            Style::default()
                                .fg(palette.accent_soft)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  {}  ", kind_label.unwrap_or("provider")), muted),
                        Span::styled(format!("● {status}"), Style::default().fg(color)),
                    ]));
                    // Plan / source note + freshness on one line.
                    let mut info = Vec::new();
                    if let Some(note) = usage.and_then(|u| u.source_note.as_deref()) {
                        info.push(terminal_text(note));
                    }
                    if let Some(m) = meta {
                        if let Some(t) = m.fetched_at_unix {
                            info.push(format!(
                                "{} {} ago",
                                if m.stale { "cached" } else { "updated" },
                                meh_core::usage::format_duration_compact(
                                    now.saturating_sub(t).max(0) as u64
                                )
                            ));
                        }
                        if let Some(until) = m.backoff_until_unix.filter(|t| *t > now) {
                            info.push(format!(
                                "rate-limited, retry in {}",
                                meh_core::usage::format_duration_compact((until - now) as u64)
                            ));
                        }
                    }
                    if !info.is_empty() {
                        lines.push(Line::styled(format!("  {}", info.join(" · ")), muted));
                    }
                    if let Some(error) = meta.and_then(|m| m.error.as_deref()) {
                        lines.push(Line::styled(
                            format!("  ⚠ live quota unavailable: {}", terminal_text(error)),
                            Style::default().fg(palette.warning),
                        ));
                    }
                    let windows = usage.map(|u| u.windows.as_slice()).unwrap_or_default();
                    let label_width = windows
                        .iter()
                        .map(|w| w.label.chars().count())
                        .max()
                        .unwrap_or(0)
                        .min(28);
                    for w in windows {
                        let percent = if w.used_percent.is_finite() {
                            w.used_percent.clamp(0.0, 100.0)
                        } else {
                            0.0
                        };
                        let filled =
                            ((percent * bar_width as f32 / 100.0).round() as usize).min(bar_width);
                        let bar_color = match meh_core::usage::usage_severity(percent) {
                            meh_core::usage::UsageSeverity::Ok => palette.success,
                            meh_core::usage::UsageSeverity::Warn => palette.warning,
                            meh_core::usage::UsageSeverity::Critical => palette.error,
                        };
                        // Recomputed live from the absolute deadline on every frame.
                        let reset = match (w.reset_at_unix, w.remaining_secs) {
                            (Some(at), _) if at <= now => "resetting…".to_string(),
                            (Some(at), _) => format!(
                                "resets in {}",
                                meh_core::usage::format_reset_eta(at, now, offset)
                            ),
                            (None, Some(secs)) => format!(
                                "resets in {}",
                                meh_core::usage::format_duration_compact(secs)
                            ),
                            (None, None) => String::new(),
                        };
                        lines.push(Line::from(vec![
                            Span::raw(format!("  {:<label_width$} ", terminal_text(&w.label))),
                            Span::styled("█".repeat(filled), Style::default().fg(bar_color)),
                            Span::styled("░".repeat(bar_width - filled), muted),
                            Span::styled(
                                format!(" {percent:>3.0}% used"),
                                Style::default().fg(bar_color),
                            ),
                            Span::styled(format!(" ({:.0}% left)", 100.0 - percent), muted),
                            Span::styled(
                                if reset.is_empty() {
                                    String::new()
                                } else {
                                    format!("  {reset}")
                                },
                                muted,
                            ),
                        ]));
                    }
                    for t in usage
                        .map(|u| u.reset_tickets.as_slice())
                        .unwrap_or_default()
                    {
                        lines.push(Line::raw(format!(
                            "  Ticket: {} · {} · remaining {}",
                            terminal_text(&t.label),
                            if t.eligible {
                                "eligible"
                            } else {
                                "unavailable"
                            },
                            t.remaining_count
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "unknown".into())
                        )));
                    }
                    if usage.is_none() && meta.is_none_or(|m| m.error.is_none()) {
                        lines.push(Line::styled("  no live quota endpoint", muted));
                    }
                    let local = match d.history.by_provider.iter().find(|x| x.provider_id == *id) {
                        Some(stats) => {
                            let cost = if stats.plan_covered_requests > 0
                                && stats.estimated_cost_usd <= f64::EPSILON
                            {
                                "plan-covered".to_string()
                            } else {
                                format!("${:.2} est.", stats.estimated_cost_usd)
                            };
                            format!(
                                "  local: {} tokens · {} requests · {cost}",
                                compact_count(stats.tokens.total()),
                                stats.requests
                            )
                        }
                        None => "  local: no recorded usage".into(),
                    };
                    lines.push(Line::styled(local, muted));
                }
                let tickets = eligible_tickets(d);
                if let Some((provider, ticket)) = tickets.get(d.selected_ticket) {
                    focus_line = lines.len();
                    lines.push(Line::raw(format!(
                        " Selected: {}:{}",
                        terminal_text(provider),
                        terminal_text(ticket)
                    )));
                }
                lines.push(Line::raw(if d.confirm_ticket {
                    "Confirm ticket use? Enter confirms · Esc cancels"
                } else {
                    "R refresh · ↑↓ select ticket · PgUp/PgDn scroll · Tab switch · Esc close"
                }));
            } else {
                let filter = FILTERS[d.log_filter.min(FILTERS.len() - 1)];
                lines.push(Line::raw(format!(
                    "Filter: {} (↑/↓)",
                    filter.map(|k| k.label()).unwrap_or("All")
                )));
                for e in d
                    .reset_events
                    .iter()
                    .filter(|e| filter.is_none_or(|k| k == e.kind))
                {
                    lines.push(Line::raw(format!(
                        "{} · {} · {} · {}",
                        e.occurred_at_unix,
                        terminal_text(&e.provider_id),
                        e.kind.label(),
                        terminal_text(&e.note)
                    )));
                }
                lines.push(Line::raw("Tab quotas · R refresh · Esc close"));
            }
            let scroll = if d.usage_scroll > 0 {
                d.usage_scroll
                    .min(lines.len().saturating_sub(inner_h) as u16)
            } else {
                scroll_window(focus_line, lines.len(), inner_h)
            };
            frame.render_widget(
                Paragraph::new(lines)
                    .block(block)
                    .wrap(Wrap { trim: false })
                    .scroll((scroll, 0)),
                area,
            );
        }
        ActiveModal::History => {
            let h = &d.history;
            let t = h.total_tokens;
            let mut lines = vec![
                Line::raw(format!(
                    "Sessions {} · Estimated cost ${:.4}",
                    h.total_sessions, h.total_estimated_cost_usd
                )),
                Line::raw(format!(
                    "Input {}  Output {}  Cache read {}  Cache write {}  Reasoning {}",
                    t.input_tokens,
                    t.output_tokens,
                    t.cache_read_tokens,
                    t.cache_write_tokens,
                    t.reasoning_tokens
                )),
                Line::raw("Provider breakdown:"),
            ];
            for p in &h.by_provider {
                lines.push(Line::raw(format!(
                    " {} · {} requests · {} tokens · ${:.4} · {} plan covered",
                    terminal_text(&p.provider_id),
                    p.requests,
                    p.tokens.total(),
                    p.estimated_cost_usd,
                    p.plan_covered_requests
                )));
            }
            lines.push(Line::raw("Model breakdown:"));
            if d.history_models.is_empty() {
                lines.push(Line::raw(" No model usage recorded."));
            }
            for m in &d.history_models {
                lines.push(Line::raw(format!(
                    " {}:{} · {} requests · {} tokens · ${:.4}",
                    terminal_text(&m.provider_id),
                    if m.model_id.is_empty() {
                        "(unknown)".into()
                    } else {
                        terminal_text(&m.model_id)
                    },
                    m.usage.requests,
                    m.usage.tokens.total(),
                    m.usage.estimated_cost_usd
                )));
            }
            lines.push(Line::raw(daily_trend(&d.history_daily)));
            lines.push(Line::raw("Recent sessions (↑/↓, Enter inspect):"));
            for (i, s) in h.recent_sessions.iter().enumerate() {
                lines.push(Line::raw(format!(
                    "{} {} · {}:{} · {} tokens",
                    if i == d.selected_session { "›" } else { " " },
                    terminal_text(&s.title),
                    terminal_text(&s.provider_id),
                    terminal_text(&s.model_id),
                    s.tokens.total()
                )));
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .block(popup_panel(
                        &state.config.theme,
                        " History (PgUp/PgDn scroll) ",
                        palette,
                    ))
                    .scroll((d.history_scroll, 0))
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
        ActiveModal::Sessions => {
            let block = popup_panel(&state.config.theme, " Sessions ", palette);
            let inner_h = usize::from(block.inner(area).height);
            let mut lines = vec![Line::raw(
                "↑/↓ select · Enter message · r refresh · Esc close",
            )];
            if d.sessions.is_empty() {
                lines.push(Line::raw("No sessions found."));
            }
            for (i, session) in d.sessions.iter().enumerate() {
                let model_display = match (session.provider.as_deref(), session.model.as_deref()) {
                    (Some(p), Some(m)) => format!("{}:{}", terminal_text(p), terminal_text(m)),
                    (Some(p), None) => terminal_text(p),
                    _ => "-".into(),
                };
                let label = format!(
                    "{} {} {} · {} · {}{}",
                    if i == d.selected_remote_session {
                        "›"
                    } else {
                        " "
                    },
                    terminal_text(&session.id),
                    if session.is_current {
                        "(this session)"
                    } else {
                        ""
                    },
                    terminal_text(&session.cwd),
                    model_display,
                    if session.same_project && !session.is_current {
                        " · same project: edits may conflict"
                    } else {
                        ""
                    }
                );
                lines.push(Line::styled(
                    label,
                    if i == d.selected_remote_session {
                        Style::default()
                            .fg(palette.accent_glow)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(palette.text_primary)
                    },
                ));
            }
            if let Some(message) = &d.session_message {
                lines.push(Line::raw(""));
                lines.push(Line::raw(format!("Message: {}", terminal_text(message))));
                lines.push(Line::raw("Enter send · Esc cancel"));
            }
            let focus = if d.session_message.is_some() {
                lines.len().saturating_sub(1)
            } else {
                d.selected_remote_session + 1
            };
            let scroll = scroll_window(focus, lines.len(), inner_h);
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(block)
                    .scroll((scroll, 0)),
                area,
            );
        }
        _ => {}
    }
}

fn daily_trend(days: &[meh_storage::DailyUsagePoint]) -> String {
    let Some(last) = days.last() else {
        return "Daily tokens (UTC): no data".into();
    };
    let end = last.day_since_unix_epoch;
    let start = end.saturating_sub(29).max(days[0].day_since_unix_epoch);
    let values: Vec<u64> = (start..=end)
        .map(|day| {
            days.binary_search_by_key(&day, |p| p.day_since_unix_epoch)
                .ok()
                .map_or(0, |i| days[i].usage.tokens.total())
        })
        .collect();
    let max = values.iter().copied().max().unwrap_or(0);
    let bars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let chart: String = values
        .iter()
        .map(|v| {
            let level = if max == 0 {
                0
            } else {
                ((*v as u128 * 7) / max as u128) as usize
            };
            bars[level]
        })
        .collect();
    let date = |day: i64| {
        day.checked_mul(86_400)
            .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
            .map(|value| value.date().to_string())
            .unwrap_or_else(|| format!("day {day}"))
    };
    format!(
        "Daily tokens (UTC {}–{}): {chart} · peak {max}",
        date(start),
        date(end)
    )
}

/// The `/login` "Local CLIs" summary row, or nothing when detection has not run.
fn local_cli_status_lines(
    availability: Option<crate::cli_detect::CliAvailability>,
    palette: &UiPalette,
) -> Vec<Line<'static>> {
    let Some(cli) = availability else {
        return Vec::new();
    };
    let badge = |name: &'static str, found: bool| {
        let (mark, color) = if found {
            ("✓", palette.success)
        } else {
            ("✗", palette.text_muted)
        };
        Span::styled(format!("{name} {mark}  "), Style::default().fg(color))
    };
    vec![
        Line::from(vec![
            Span::styled("Local CLIs: ", Style::default().fg(palette.text_muted)),
            badge("claude", cli.claude),
            badge("codex", cli.codex),
            badge("opencode", cli.opencode),
        ]),
        Line::raw(""),
    ]
}
