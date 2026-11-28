use crate::{
    commands,
    completion::{Completion, CompletionKind},
    dashboard::{
        catalog_models_for_provider, eligible_tickets, login_model_suggestion, model_picker_rows,
        provider_status_label, selectable_model_indices, ModelPickerRow, FILTERS, TEMPLATES,
    },
    theme::{preset_name, ThemeSliderState, UiPalette, PRESETS},
    timeline::{terminal_text, TimelineView},
    ActiveModal, AppState, PendingSecretPrompt, ToastNotification,
};
use meh_core::{
    format_context_window, format_model_ref, format_usd_rate, is_plan_covered_kind,
    PermissionDecision, PermissionMode, PermissionPolicy, ToolPermissionOverride, MANAGED_TOOLS,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};
use unicode_segmentation::UnicodeSegmentation;

fn composer_height(state: &AppState) -> u16 {
    let lines = state.input.split('\n').count().clamp(1, 6);
    lines as u16 + 2
}

fn activity_height(state: &AppState) -> u16 {
    if state.agent_busy || !state.queued_prompts.is_empty() {
        1
    } else {
        0
    }
}

fn shell_layout(area: Rect, composer_h: u16, activity_h: u16) -> [Rect; 5] {
    Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(0),
        Constraint::Length(activity_h),
        Constraint::Length(composer_h),
        Constraint::Length(2),
    ])
    .areas(area)
}

pub(crate) fn timeline_area(area: Rect, state: &AppState) -> Rect {
    Block::bordered().inner(shell_layout(area, composer_height(state), activity_height(state))[1])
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

    let [header, timeline, activity, composer, footer] =
        shell_layout(area, composer_height(state), activity_height(state));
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
    let header_lines = vec![
        Line::from(vec![
            Span::styled(
                " (=^･ω･^=) Meow Harness ",
                Style::default()
                    .fg(palette.accent_glow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {provider_model}"),
                Style::default().fg(palette.text_primary),
            ),
        ]),
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!(" {mode} "),
                Style::default()
                    .fg(palette.surface)
                    .bg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  Providers: {}", state.config.providers.len()),
                Style::default().fg(palette.text_muted),
            ),
            Span::styled(
                format!("  {}", startup_summary(state)),
                Style::default().fg(palette.accent_soft),
            ),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(header_lines).block(panel("", &palette)),
        header,
    );

    let block = panel(" Session Timeline ", &palette);
    let inner = block.inner(timeline);
    frame.render_widget(block, timeline);
    let view = TimelineView::new(&state.timeline, inner.width, &palette);
    let offset = state.scroll_offset.min(view.max_offset(inner.height));
    view.draw(frame, inner, offset);

    if activity.height > 0 {
        draw_activity_bar(frame, state, activity, &palette);
    }

    draw_composer(frame, state, composer, &palette);

    let config = &state.config.theme;
    let position = if offset == 0 {
        "Latest".into()
    } else {
        format!("↑ {offset} rows")
    };
    let newline_label = format_chord_label(&state.config.keybindings.newline);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!(
                        " {} · H{}° S{}% L{}%",
                        preset_name(config.preset),
                        config.hue,
                        config.saturation,
                        config.lightness
                    ),
                    Style::default().fg(palette.accent_soft),
                ),
                Span::raw(format!("  │  {provider_model}")),
            ]),
            Line::raw(format!(
                " {position}  │  PgUp/PgDn scroll  ·  {newline_label} newline  ·  Tab/Enter complete  ·  /model  ·  /permissions  ·  /help"
            )),
        ])
        .style(Style::default().fg(palette.text_muted)),
        footer,
    );

    let toast_area = if state.modal == ActiveModal::None {
        let mut free = inner;
        if let Some(popup) = &state.completion.popup {
            draw_completion(frame, popup, inner, &palette);
            free.height = inner
                .height
                .saturating_sub(completion_height(popup, inner.height));
        }
        if free.height >= 3 {
            free
        } else {
            header
        }
    } else {
        header
    };
    if let Some(toast) = state.active_toast() {
        draw_toast(frame, toast, toast_area, &palette);
    }
    if state.modal != ActiveModal::None {
        draw_modal(frame, state, &palette);
    }
    if let Some(approval) = &state.pending_approval {
        let area = centered(100, 24, frame.area());
        frame.render_widget(Clear, area);
        let block = popup_panel(
            " Tool approval: Y approve · N/Esc deny · ↑↓ scroll ",
            &palette,
        );
        let content = format!(
            "Tool: {}\n\n{}",
            terminal_text(&approval.name),
            approval
                .arguments
                .lines()
                .map(terminal_text)
                .collect::<Vec<_>>()
                .join("\n")
        );
        frame.render_widget(
            Paragraph::new(content)
                .block(block)
                .wrap(Wrap { trim: false })
                .scroll((approval.scroll, 0)),
            area,
        );
    }
    if let Some(secret) = &state.pending_secret {
        draw_secret_prompt(frame, secret, &palette);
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

fn panel<'a>(title: impl Into<Line<'a>>, palette: &UiPalette) -> Block<'a> {
    Block::bordered()
        .title(title)
        .border_style(Style::default().fg(palette.border))
}

pub(crate) fn popup_panel<'a>(title: impl Into<Line<'a>>, palette: &UiPalette) -> Block<'a> {
    panel(title, palette)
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
    const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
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
    let frame_idx = ((elapsed.as_millis() / 100) as usize) % SPINNER.len();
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
            format!(" {} ", SPINNER[frame_idx]),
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
        if !state.queued_prompts.is_empty() {
            spans.push(Span::styled(
                format!("  │  Queued: {}", state.queued_prompts.len()),
                Style::default()
                    .fg(palette.warning)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(Span::styled(
            format!("  │  Esc interrupt · Enter queue · {steer_label} steer"),
            Style::default().fg(palette.text_muted),
        ));
    } else if let Some(next) = state.queued_prompts.front() {
        let preview: String = next.lines().next().unwrap_or("").chars().take(48).collect();
        spans.push(Span::styled(
            format!(
                " Queued ({}): {}",
                state.queued_prompts.len(),
                terminal_text(&preview)
            ),
            Style::default().fg(palette.accent_soft),
        ));
    }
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
    let block = panel(title, palette).border_style(Style::default().fg(palette.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 3 || inner.height == 0 {
        return;
    }

    if state.input.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "> ",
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
            frame.set_cursor_position((inner.x + 2, inner.y));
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
                if cells + width >= usize::from(inner.width - 2) {
                    break;
                }
                cells += width;
                hstart = index;
            }
            cursor_cells = cells;
            let marker = if hstart > 0 {
                "‹ "
            } else if row_idx == 0 {
                "> "
            } else {
                "· "
            };
            (&slice[hstart..], marker)
        } else {
            (slice, if row_idx == 0 { "> " } else { "· " })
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
        frame.set_cursor_position((inner.x + 2 + cursor_cells as u16, cy));
    }
}

fn completion_height(popup: &Completion, available: u16) -> u16 {
    (popup.suggestions.len().min(8) as u16 + 2).min(available)
}

fn draw_completion(frame: &mut Frame, popup: &Completion, area: Rect, palette: &UiPalette) {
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
        Paragraph::new(lines).block(popup_panel(title, palette)),
        rect,
    );
}

fn draw_toast(frame: &mut Frame, toast: &ToastNotification, area: Rect, palette: &UiPalette) {
    if area.height < 3 || area.width < 4 {
        return;
    }
    let width = area.width.min(70);
    let rect = Rect::new(area.right() - width, area.y, width, area.height.min(4));
    let block = panel(" Esc dismiss ", palette)
        .style(
            Style::default()
                .bg(palette.recovery_bg)
                .fg(palette.text_primary),
        )
        .border_style(Style::default().fg(palette.accent));
    let title = Line::styled(
        terminal_text(&toast.title),
        Style::default()
            .fg(palette.accent_glow)
            .add_modifier(Modifier::BOLD),
    );
    let body = Line::raw(terminal_text(&toast.body));
    let lines = if rect.height >= 4 {
        vec![title, body]
    } else {
        let mut spans = title.spans;
        spans.push(Span::raw("  "));
        spans.extend(body.spans);
        vec![Line::from(spans)]
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

fn draw_secret_prompt(frame: &mut Frame, prompt: &PendingSecretPrompt, palette: &UiPalette) {
    let area = centered(86, 17, frame.area());
    frame.render_widget(Clear, area);
    let block = popup_panel(
        " Secret Request (hidden from agent) · Enter approve · Esc decline ",
        palette,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let env_var = meh_core::secret_env_var(&prompt.name, prompt.delivery);
    let masked = if prompt.use_stored && prompt.value.is_empty() && prompt.has_stored_persistent {
        "[using stored persistent secret — type to overwrite]".to_string()
    } else {
        "•".repeat(prompt.value.chars().count().min(48))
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
    let block = popup_panel(title, palette);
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
    let list_block = panel(" Providers & Models ", palette);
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
            .block(panel(" Model Info ", palette))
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
    let block = popup_panel(" Permissions (/permissions) ", palette);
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
                "•".repeat(form.value.chars().count().min(48)),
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
            "↑/↓ or Tab field · ←/→ toggle Scope/Delivery · Enter save · Esc back",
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
                .block(popup_panel(" Add Secret (/secrets) ", palette))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    let block = popup_panel(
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
    let block = popup_panel(title, palette);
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
    let config = &state.theme_slider.config;
    let palette = UiPalette::for_config(config, state.light_terminal);
    let narrow = frame.area().width < 56;
    let area = centered(82, if narrow { 19 } else { 16 }, frame.area());
    let block = popup_panel(" Theme Customizer (/theme) ", &palette);
    let body = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let [presets, sliders, preview, hints, status] = Layout::vertical([
        Constraint::Length(if narrow { 4 } else { 2 }),
        Constraint::Length(4),
        Constraint::Length(if narrow { 4 } else { 3 }),
        Constraint::Length(3),
        Constraint::Min(0),
    ])
    .areas(body);

    let mut chips = Vec::new();
    for (i, preset) in PRESETS.iter().enumerate() {
        let mut style = Style::default().fg(palette.accent_soft);
        if *preset == config.preset {
            style = Style::default()
                .fg(palette.surface)
                .bg(palette.accent)
                .add_modifier(Modifier::BOLD);
        }
        chips.push(Span::styled(
            format!(" [{}] {} ", i + 1, preset_name(*preset)),
            style,
        ));
    }
    frame.render_widget(
        Paragraph::new(
            chips
                .chunks(if narrow { 1 } else { 2 })
                .map(|pair| Line::from(pair.to_vec()))
                .collect::<Vec<_>>(),
        ),
        presets,
    );

    let rows = [
        ("Hue", config.hue, 360, "°"),
        ("Saturation", u16::from(config.saturation), 100, "%"),
        ("Lightness", u16::from(config.lightness), 100, "%"),
        ("Contrast", u16::from(config.contrast_boost), 50, "%"),
    ];
    let bar_width = usize::from(sliders.width.saturating_sub(23)).min(36);
    let rows = rows
        .into_iter()
        .enumerate()
        .map(|(i, (name, value, max, unit))| {
            let selected = i == state.theme_slider.selected_slider;
            let marker = if selected { "›" } else { " " };
            let style = if selected {
                Style::default()
                    .fg(palette.accent_glow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            let bar = ThemeSliderState::render_bar(value, max, bar_width);
            Line::from(vec![
                Span::styled(format!("{marker} {name:<10} "), style),
                Span::styled(format!("[{bar}]"), Style::default().fg(palette.accent)),
                Span::styled(format!(" {value:>3}{unit}"), style),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(rows), sliders);

    let brand = Span::styled(
        " Meow Harness ",
        Style::default()
            .fg(palette.accent_glow)
            .add_modifier(Modifier::BOLD),
    );
    let ready = Span::styled(" ● Ready ", Style::default().fg(palette.success));
    let reset = Span::styled(
        " Reset Occurred! ",
        Style::default()
            .fg(palette.accent_glow)
            .bg(palette.recovery_bg),
    );
    let sample = if narrow {
        vec![Line::from(brand), Line::from(vec![ready, reset])]
    } else {
        vec![Line::from(vec![brand, ready, reset])]
    };
    frame.render_widget(
        Paragraph::new(sample).block(panel(" Live Preview ", &palette)),
        preview,
    );
    frame.render_widget(
        Paragraph::new(
            " ↑/↓ select · ←/→ ±1 · Shift+←/→ ±10\n 1–4 preset · r reset · Enter save · Esc cancel",
        )
        .style(Style::default().fg(palette.text_muted))
        .wrap(Wrap { trim: false }),
        hints,
    );
    if let Some(error) = &state.theme_error {
        frame.render_widget(
            Paragraph::new(terminal_text(error)).style(Style::default().fg(palette.error)),
            status,
        );
    }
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

            let left_block = panel(" Providers ", palette).border_style(Style::default().fg(
                if !d.providers_focus_models {
                    palette.border_focused
                } else {
                    palette.border
                },
            ));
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

            let right_block = panel(" Details & Models ", palette).border_style(
                Style::default().fg(if d.providers_focus_models {
                    palette.border_focused
                } else {
                    palette.border
                }),
            );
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
                    Paragraph::new(lines)
                        .block(panel(" Edit provider · Enter save · Esc cancel ", palette)),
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
                        "•".repeat(form.secret.chars().count().min(48)),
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
                    "↑/↓ or Tab field · → complete model · Enter save · Esc back"
                }));
                if let Some(error) = &d.login_error {
                    lines.push(Line::styled(
                        terminal_text(error),
                        Style::default().fg(palette.error),
                    ));
                }
                let block = popup_panel(" Login · Provider settings ", palette);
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
            let block = popup_panel(" Login · Select provider template ", palette);
            let inner_h = usize::from(block.inner(area).height);
            let lines: Vec<Line> = TEMPLATES
                .iter()
                .enumerate()
                .map(|(i, t)| {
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
                })
                .chain([
                    Line::raw(""),
                    Line::raw("Enter: start selected setup · Esc: cancel"),
                ])
                .collect();
            let scroll = scroll_window(d.login_template, lines.len(), inner_h);
            frame.render_widget(Paragraph::new(lines).block(block).scroll((scroll, 0)), area);
        }
        ActiveModal::Usage => {
            let block = popup_panel(" Usage ", palette);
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
                if d.usage.is_empty() {
                    lines.push(Line::raw(
                        "No usage readings available. Press R to refresh.",
                    ));
                }
                for u in &d.usage {
                    lines.push(Line::styled(
                        terminal_text(&u.provider_id),
                        Style::default().fg(palette.accent_soft),
                    ));
                    for w in &u.windows {
                        let percent = if w.used_percent.is_finite() {
                            w.used_percent.clamp(0.0, 100.0)
                        } else {
                            0.0
                        };
                        let n = (percent / 10.0).round() as usize;
                        lines.push(Line::raw(format!(
                            " {} [{}{}] {:.0}%  reset: {}",
                            terminal_text(&w.label),
                            "█".repeat(n),
                            "░".repeat(10 - n),
                            percent,
                            w.remaining_secs
                                .map(|v| format!("{v}s"))
                                .unwrap_or_else(|| "unknown".into())
                        )));
                    }
                    for t in &u.reset_tickets {
                        lines.push(Line::raw(format!(
                            " Ticket: {} · {} · remaining {}",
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
                    "↑/↓ select ticket · r use ticket · R refresh · Tab logs · Esc close"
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
            let scroll = scroll_window(focus_line, lines.len(), inner_h);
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
                    .block(popup_panel(" History (PgUp/PgDn scroll) ", palette))
                    .scroll((d.history_scroll, 0))
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
        ActiveModal::Sessions => {
            let block = popup_panel(" Sessions ", palette);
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
