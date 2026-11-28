use crate::{
    commands,
    completion::{Completion, CompletionKind},
    theme::{preset_name, ThemeSliderState, UiPalette, PRESETS},
    timeline::{terminal_text, TimelineView},
    ActiveModal, AppState, ToastNotification,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};
use unicode_segmentation::UnicodeSegmentation;

fn shell_layout(area: Rect) -> [Rect; 4] {
    Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(0),
        Constraint::Length(3),
        Constraint::Length(2),
    ])
    .areas(area)
}

pub(crate) fn timeline_area(area: Rect) -> Rect {
    Block::bordered().inner(shell_layout(area)[1])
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

    let [header, timeline, composer, footer] = shell_layout(area);
    let provider = state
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
        .or_else(|| state.config.providers.iter().find(|p| p.enabled));
    let provider_model = match provider {
        Some(provider) => format!(
            "{} / {}",
            terminal_text(&provider.id),
            provider
                .default_model
                .as_deref()
                .map(terminal_text)
                .as_deref()
                .unwrap_or("default model")
        ),
        None => "No active provider".into(),
    };
    let mode = terminal_text(&state.config.general.default_permission_mode);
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

    draw_composer(frame, state, composer, &palette);

    let config = &state.config.theme;
    let position = if offset == 0 {
        "Latest".into()
    } else {
        format!("↑ {offset} rows")
    };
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
                " {position}  │  PgUp/PgDn scroll  ·  Tab complete  ·  /help  ·  Ctrl+C exit"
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

fn panel(title: &'static str, palette: &UiPalette) -> Block<'static> {
    Block::bordered()
        .title(title)
        .border_style(Style::default().fg(palette.border))
}

fn popup_panel(title: &'static str, palette: &UiPalette) -> Block<'static> {
    panel(title, palette)
        .style(
            Style::default()
                .fg(palette.text_primary)
                .bg(palette.surface),
        )
        .border_style(Style::default().fg(palette.border_focused))
}

fn draw_composer(frame: &mut Frame, state: &AppState, area: Rect, palette: &UiPalette) {
    let block = panel(" Composer ", palette).border_style(Style::default().fg(palette.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 3 || inner.height == 0 {
        return;
    }

    let cursor = state.cursor();
    let mut start = cursor;
    let mut cells = 0;
    for (index, symbol) in state.input[..cursor].grapheme_indices(true).rev() {
        let width = Line::raw(symbol).width();
        if cells + width >= usize::from(inner.width - 2) {
            break;
        }
        cells += width;
        start = index;
    }

    let content = if state.input.is_empty() {
        Span::styled(
            "Type a message, /command, or @file",
            Style::default().fg(palette.text_muted),
        )
    } else {
        Span::styled(
            &state.input[start..],
            Style::default().fg(palette.text_primary),
        )
    };
    let marker = if start == 0 { "> " } else { "‹ " };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                marker,
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            content,
        ])),
        inner,
    );
    if state.modal == ActiveModal::None {
        frame.set_cursor_position((inner.x + 2 + cells as u16, inner.y));
    }
}

fn completion_height(popup: &Completion, available: u16) -> u16 {
    (popup.suggestions.len().min(6) as u16 + 2).min(available)
}

fn draw_completion(frame: &mut Frame, popup: &Completion, area: Rect, palette: &UiPalette) {
    let height = completion_height(popup, area.height);
    if height < 3 {
        return;
    }
    let rect = Rect::new(area.x, area.bottom() - height, area.width.min(80), height);
    let title = match popup.kind {
        CompletionKind::Command => " Commands · ↑/↓ · Tab ",
        CompletionKind::File => " Files · ↑/↓ · Tab ",
    };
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
                item.label
            ))];
            if !item.summary.is_empty() {
                spans.push(Span::raw(format!("  {}", item.summary)));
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

fn draw_modal(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    if matches!(
        state.modal,
        ActiveModal::Providers
            | ActiveModal::Login
            | ActiveModal::Usage
            | ActiveModal::History
            | ActiveModal::Sessions
    ) {
        draw_dashboard(frame, state, palette);
        return;
    }
    if state.modal == ActiveModal::ThemeSlider {
        draw_theme_modal(frame, state);
        return;
    }

    let area = centered(78, 20, frame.area());
    let (title, body) = match state.modal {
        ActiveModal::Providers => (
            " Providers (/providers) ",
            "Provider status and model selection are pending.".into(),
        ),
        ActiveModal::Usage => (
            " Usage (/usage) ",
            "Quotas, reset tickets, and event logs are pending.".into(),
        ),
        ActiveModal::History => (
            " History (/history) ",
            "Token and session history are pending.".into(),
        ),
        ActiveModal::Help => {
            let text = commands::BUILTIN_COMMANDS
                .iter()
                .map(|c| format!("{:<14} {}", c.name, c.summary))
                .collect::<Vec<_>>()
                .join("\n");
            (" Slash Commands (/help) ", text)
        }
        ActiveModal::None
        | ActiveModal::ThemeSlider
        | ActiveModal::Login
        | ActiveModal::Sessions => return,
    };
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .block(popup_panel(title, palette)),
        area,
    );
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

fn centered(width: u16, height: u16, area: Rect) -> Rect {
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
    use crate::dashboard::{eligible_tickets, FILTERS, TEMPLATES};
    let area = centered(100, 24, frame.area());
    frame.render_widget(Clear, area);
    let d = &state.dashboard;
    match state.modal {
        ActiveModal::Providers => {
            let block = popup_panel(
                " Providers · ↑/↓ provider · ←/→ model · Enter select · Esc ",
                palette,
            );
            let inner = block.inner(area);
            frame.render_widget(block, area);
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)])
                    .areas(inner);
            let lines: Vec<Line> = state
                .config
                .providers
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let status = d
                        .statuses
                        .get(&p.id)
                        .map(|s| match s {
                            meh_core::ProviderStatus::Ready => "Ready",
                            meh_core::ProviderStatus::RateLimited { .. } => "RateLimited",
                            meh_core::ProviderStatus::AuthExpired { .. } => "AuthExpired",
                            meh_core::ProviderStatus::Offline { .. } => "Offline",
                            meh_core::ProviderStatus::Disabled => "Disabled",
                        })
                        .unwrap_or("Unknown");
                    let status = if matches!(
                        d.startup.get(&p.id),
                        Some(meh_core::StartupProviderState::RecoveredSinceLastSession { .. })
                    ) {
                        "Recovered"
                    } else {
                        status
                    };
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
            frame.render_widget(
                Paragraph::new(lines).block(panel(" Providers ", palette)),
                left,
            );
            let mut details = Vec::new();
            if let Some(p) = state.config.providers.get(d.selected_provider) {
                details.push(Line::raw(format!("Auth: {:?}", p.auth_method)));
                details.push(Line::raw(format!("Status: {:?}", d.statuses.get(&p.id))));
                details.push(Line::raw("Models (←/→):"));
                if let Some(models) = d.models.get(&p.id) {
                    for (i, m) in models.iter().enumerate() {
                        details.push(Line::styled(
                            format!(
                                "{} {}",
                                if i == d.selected_model { "›" } else { " " },
                                terminal_text(&m.id)
                            ),
                            if i == d.selected_model {
                                Style::default().fg(palette.accent_glow)
                            } else {
                                Style::default().fg(palette.text_primary)
                            },
                        ));
                    }
                }
            } else {
                details.push(Line::raw("No providers configured. Use /login."));
            }
            frame.render_widget(
                Paragraph::new(details)
                    .block(panel(" Details ", palette))
                    .wrap(Wrap { trim: false }),
                right,
            );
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
                let mut fields = vec![
                    ("Provider ID", terminal_text(&form.id)),
                    (endpoint_label, terminal_text(&form.endpoint)),
                    ("Default model", terminal_text(&form.model)),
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
                    "↑/↓ or Tab field · Enter save · Esc back"
                }));
                if let Some(error) = &d.login_error {
                    lines.push(Line::styled(
                        terminal_text(error),
                        Style::default().fg(palette.error),
                    ));
                }
                frame.render_widget(
                    Paragraph::new(lines)
                        .block(popup_panel(" Login · Provider settings ", palette))
                        .wrap(Wrap { trim: false }),
                    area,
                );
                return;
            }
            let lines: Vec<Line> = TEMPLATES
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    Line::styled(
                        format!("{} {t}", if i == d.login_template { "›" } else { " " }),
                        if i == d.login_template {
                            Style::default().fg(palette.accent_glow)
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
            frame.render_widget(
                Paragraph::new(lines)
                    .block(popup_panel(" Login · Select provider template ", palette)),
                area,
            );
        }
        ActiveModal::Usage => {
            let mut lines = vec![Line::styled(
                if d.usage_tab == 0 {
                    "[Quotas & Tickets]   Reset Event Log"
                } else {
                    " Quotas & Tickets   [Reset Event Log]"
                },
                Style::default().fg(palette.accent_glow),
            )];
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
                    lines.push(Line::raw(format!(
                        " Selected: {} / {}",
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
            frame.render_widget(
                Paragraph::new(lines)
                    .block(popup_panel(" Usage ", palette))
                    .wrap(Wrap { trim: false }),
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
                    " {} / {} · {} requests · {} tokens · ${:.4}",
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
                    "{} {} · {} / {} · {} tokens",
                    if i == d.selected_session { "›" } else { " " },
                    terminal_text(&s.title),
                    terminal_text(&s.provider_id),
                    terminal_text(&s.model_id),
                    s.tokens.total()
                )));
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .block(popup_panel(" History ", palette))
                    .scroll((d.history_scroll, 0))
                    .wrap(Wrap { trim: false }),
                area,
            );
        }
        ActiveModal::Sessions => {
            let mut lines = vec![Line::raw(
                "↑/↓ select · Enter message · r refresh · Esc close",
            )];
            if d.sessions.is_empty() {
                lines.push(Line::raw("No sessions found."));
            }
            for (i, session) in d.sessions.iter().enumerate() {
                let label = format!(
                    "{} {} {} · {} · {} / {}{}",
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
                    session
                        .provider
                        .as_deref()
                        .map(terminal_text)
                        .unwrap_or_else(|| "-".into()),
                    session
                        .model
                        .as_deref()
                        .map(terminal_text)
                        .unwrap_or_else(|| "-".into()),
                    if session.same_project && !session.is_current {
                        " · same project: edits may conflict"
                    } else {
                        ""
                    }
                );
                lines.push(Line::styled(
                    label,
                    if i == d.selected_remote_session {
                        Style::default().fg(palette.accent_glow)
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
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(popup_panel(" Sessions ", palette)),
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
