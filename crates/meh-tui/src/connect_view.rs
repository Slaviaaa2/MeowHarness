//! Rendering of the `/connect` connector hub (list + detail, form/confirm bar).

use crate::connect_modal::{
    describe_result, mcp_rows, preset_command, target_file, ConnectConfirm, ConnectForm,
    ConnectMcpServer, ConnectScope, ConnectTab, FormKind, McpRow,
};
use crate::{theme::UiPalette, timeline::terminal_text, view, AppState};
use meh_core::{
    mcp_connector, AppLink, McpConnectorCatalogEntry, RemoteAccessMode, RemoteHostConfig,
    MCP_CONNECTOR_CATALOG,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};

/// Single-line, control-free text from runtime or user data.
fn clean(text: &str) -> String {
    terminal_text(text)
}

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

fn muted(p: &UiPalette, text: impl Into<String>) -> Line<'static> {
    Line::styled(text.into(), fg(p.text_muted))
}

fn heading(p: &UiPalette, text: impl Into<String>) -> Line<'static> {
    Line::styled(text.into(), fg(p.accent).add_modifier(Modifier::BOLD))
}

fn field(p: &UiPalette, label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label}: "), fg(p.text_muted)),
        Span::styled(clean(value), fg(p.text_primary)),
    ])
}

pub(crate) fn draw(frame: &mut Frame, state: &AppState, p: &UiPalette) {
    let screen = frame.area();
    let area = Rect::new(
        1,
        1,
        screen.width.saturating_sub(2),
        screen.height.saturating_sub(2),
    )
    .intersection(screen);
    frame.render_widget(Clear, area);
    let block = view::popup_panel(&state.config.theme, " Connector Hub (/connect) ", p);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let ui = &state.connect_ui;

    // Form/confirm bar when active, otherwise the key hints for this tab.
    let bar = bar_content(state, p);
    let (bar_lines, bar_title, bar_color, focus) = match bar {
        Some(bar) => (bar.lines, Some(bar.title), bar.color, bar.focus),
        None => (vec![muted(p, hints(ui.tab))], None, p.text_muted, 0),
    };
    let framed = bar_title.is_some();
    let text_width = inner.width.saturating_sub(if framed { 2 } else { 0 });
    let mut bar_paragraph = Paragraph::new(bar_lines).wrap(Wrap { trim: false });
    let content_height = bar_paragraph.line_count(text_width.max(1));
    let wanted = content_height + if framed { 2 } else { 0 };
    let bar_height = u16::try_from(wanted)
        .unwrap_or(u16::MAX)
        .min(inner.height.saturating_sub(1));

    let status = status_line(state, p);
    let [tabs_area, body, status_area, bar_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(u16::from(status.is_some())),
        Constraint::Length(bar_height),
    ])
    .areas(inner);

    draw_tabs(frame, ui.tab, tabs_area, p);
    draw_body(frame, state, body, p);
    if let Some(status) = status {
        frame.render_widget(Paragraph::new(status), status_area);
    }
    if let Some(title) = bar_title {
        let visible = usize::from(bar_area.height.saturating_sub(2));
        let scroll = view::scroll_window(focus, content_height, visible);
        bar_paragraph = bar_paragraph
            .scroll((scroll, 0))
            .style(fg(p.text_primary).bg(p.code_bg))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(fg(bar_color))
                    .title(title),
            );
    }
    frame.render_widget(bar_paragraph, bar_area);
}

fn hints(tab: ConnectTab) -> &'static str {
    match tab {
        ConnectTab::Mcp => {
            "←/→ tabs · ↑/↓ select · Enter add · n custom · s scope · d remove · t reconnect · Esc close"
        }
        ConnectTab::Apps => {
            "←/→ tabs · ↑/↓ select · Enter set up · d remove · c show config · t test meh --acp · Esc close"
        }
        ConnectTab::Agents => "←/→ tabs · ↑/↓ select · n add · d remove · Esc close",
        ConnectTab::Remotes => {
            "←/→ tabs · ↑/↓ select · n add · m mode · t test · d remove · Esc close"
        }
    }
}

fn status_line(state: &AppState, p: &UiPalette) -> Option<Line<'static>> {
    let ui = &state.connect_ui;
    if let Some((ok, message)) = &ui.notice {
        let color = if *ok { p.success } else { p.error };
        return Some(Line::styled(clean(message), fg(color)));
    }
    ui.pending
        .as_ref()
        .map(|pending| Line::styled(format!("⟳ {}", clean(pending)), fg(p.accent_glow)))
}

fn draw_tabs(frame: &mut Frame, active: ConnectTab, area: Rect, p: &UiPalette) {
    let spans: Vec<Span> = ConnectTab::ALL
        .iter()
        .flat_map(|tab| {
            let style = if *tab == active {
                fg(p.surface).bg(p.accent).add_modifier(Modifier::BOLD)
            } else {
                fg(p.text_muted)
            };
            [
                Span::styled(format!(" {} ", tab.label()), style),
                Span::raw(" "),
            ]
        })
        .collect();
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_body(frame: &mut Frame, state: &AppState, area: Rect, p: &UiPalette) {
    let [list, detail] = if area.width >= 72 {
        Layout::horizontal([Constraint::Percentage(44), Constraint::Percentage(56)]).areas(area)
    } else {
        Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(area)
    };
    let ui = &state.connect_ui;
    let (title, rows, content) = match ui.tab {
        ConnectTab::Mcp => (
            format!(" Connectors · scope: {} ", ui.scope.label()),
            mcp_list(state, p),
            mcp_detail(state, p),
        ),
        ConnectTab::Apps => (
            " Use Meow Harness from… ".to_string(),
            app_list(state, p),
            app_detail(state, p),
        ),
        ConnectTab::Agents => (
            " External ACP agents ".to_string(),
            agent_list(state, p),
            agent_detail(state, p),
        ),
        ConnectTab::Remotes => (
            " Remotes ".to_string(),
            remote_list(state, p),
            remote_detail(state, p),
        ),
    };
    let selected = ui.selected.min(rows.len().saturating_sub(1));
    let empty = rows.is_empty();
    let rows: Vec<Line> = rows
        .into_iter()
        .enumerate()
        .map(|(index, mut row)| {
            let is_selected = index == selected;
            let marker = if is_selected { "› " } else { "  " };
            row.spans.insert(0, Span::styled(marker, fg(p.accent)));
            if is_selected {
                row.style = row.style.add_modifier(Modifier::BOLD);
            }
            row
        })
        .collect();
    let rows = if empty {
        vec![muted(
            p,
            match ui.tab {
                ConnectTab::Agents => "No ACP agents yet. Press n to add one.",
                ConnectTab::Remotes => "No remotes yet. Press n to add one.",
                ConnectTab::Mcp | ConnectTab::Apps => "Loading…",
            },
        )]
    } else {
        rows
    };
    let scroll = view::scroll_window(
        selected,
        rows.len(),
        usize::from(list.height.saturating_sub(2)),
    );
    frame.render_widget(
        Paragraph::new(rows).scroll((scroll, 0)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(fg(p.border_focused))
                .title(title),
        ),
        list,
    );

    let paragraph = Paragraph::new(content).wrap(Wrap { trim: false });
    let overflow = paragraph
        .line_count(detail.width.saturating_sub(2).max(1))
        .saturating_sub(usize::from(detail.height.saturating_sub(2)));
    let offset = ui
        .detail_scroll
        .min(u16::try_from(overflow).unwrap_or(u16::MAX));
    frame.render_widget(
        paragraph.scroll((offset, 0)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(fg(p.border))
                .title(if overflow > 0 {
                    " Detail (PgUp/PgDn) "
                } else {
                    " Detail "
                }),
        ),
        detail,
    );
}

fn runtime_available(state: &AppState, name: &str) -> Option<bool> {
    state
        .connect
        .runtimes
        .iter()
        .find(|(runtime, _)| runtime == name)
        .map(|(_, found)| *found)
}

fn runtime_span(state: &AppState, name: &str, p: &UiPalette) -> Span<'static> {
    let (mark, color) = match runtime_available(state, name) {
        Some(true) => ("✓", p.success),
        Some(false) => ("✗", p.error),
        None => ("?", p.text_muted),
    };
    Span::styled(format!("{name} {mark}  "), fg(color))
}

fn mcp_list(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    mcp_rows(&state.connect, state.connect_ui.scope)
        .iter()
        .map(|row| match row {
            McpRow::Preset { entry, server } => {
                let status = match server {
                    Some(server) => Span::styled(
                        format!("✓ Configured ({})  ", server.scope.label()),
                        fg(p.success),
                    ),
                    None => Span::styled("Available  ", fg(p.text_muted)),
                };
                let mut spans = vec![
                    Span::styled(format!("{:<11} ", entry.display_name), fg(p.text_primary)),
                    status,
                ];
                spans.extend(
                    entry
                        .required_runtimes
                        .iter()
                        .map(|runtime| runtime_span(state, runtime, p)),
                );
                Line::from(spans)
            }
            McpRow::Custom(server) => Line::from(vec![
                Span::styled(format!("{:<11} ", clean(&server.name)), fg(p.text_primary)),
                Span::styled(
                    format!("✓ Configured ({})  ", server.scope.label()),
                    fg(p.success),
                ),
                Span::styled("custom", fg(p.text_muted)),
            ]),
        })
        .collect()
}

fn server_lines(server: &ConnectMcpServer, p: &UiPalette) -> Vec<Line<'static>> {
    let connection = match server.connected {
        Some(true) => format!("connected · {} tools", server.tool_count),
        Some(false) => "not connected".into(),
        None => "connection unknown".into(),
    };
    vec![
        Line::styled(
            format!(
                "✓ {} ({}) · {} · {connection}",
                clean(&server.name),
                server.scope.label(),
                clean(&server.transport)
            ),
            fg(p.success),
        ),
        muted(p, clean(&server.summary)),
    ]
}

fn scope_line(state: &AppState, scope: ConnectScope, p: &UiPalette) -> Line<'static> {
    field(
        p,
        "Target scope",
        &format!("{} → {}", scope.label(), target_file(state, scope)),
    )
}

fn mcp_detail(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    let ui = &state.connect_ui;
    let rows = mcp_rows(&state.connect, ui.scope);
    match rows.get(ui.selected.min(rows.len().saturating_sub(1))) {
        Some(McpRow::Preset { entry, .. }) => preset_detail(state, entry, p),
        Some(McpRow::Custom(server)) => {
            let mut lines = vec![heading(p, clean(&server.name))];
            lines.extend(server_lines(server, p));
            lines.push(muted(p, "Custom server · d removes it."));
            lines
        }
        None => vec![muted(p, "Select a connector.")],
    }
}

fn preset_detail(
    state: &AppState,
    entry: &McpConnectorCatalogEntry,
    p: &UiPalette,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        heading(p, format!("{} ({})", entry.display_name, entry.category)),
        Line::raw(entry.description),
    ];
    lines.extend(
        state
            .connect
            .mcp_servers
            .iter()
            .filter(|server| crate::connect_modal::matches_preset(server, entry))
            .flat_map(|server| server_lines(server, p)),
    );
    lines.push(field(p, "Transport", entry.transport.label()));
    lines.push(field(p, "Command", &preset_command(state, entry)));
    let mut runtimes = vec![Span::styled("Runtimes: ", fg(p.text_muted))];
    runtimes.extend(
        entry
            .required_runtimes
            .iter()
            .map(|runtime| runtime_span(state, runtime, p)),
    );
    lines.push(Line::from(runtimes));
    if !entry.optional_apps.is_empty() {
        let mut apps = vec![Span::styled("Optional apps: ", fg(p.text_muted))];
        apps.extend(
            entry
                .optional_apps
                .iter()
                .map(|app| runtime_span(state, app, p)),
        );
        lines.push(Line::from(apps));
    }
    if !entry.required_secret_env.is_empty() {
        lines.push(Line::styled(
            format!("Secrets: {}", entry.required_secret_env.join(", ")),
            fg(p.warning),
        ));
        lines.push(muted(
            p,
            "Read from your environment or /secrets — never written to mcp.json.",
        ));
    }
    lines.push(field(p, "Setup", entry.setup_notes));
    if let Some(install) = entry.optional_install_cmd {
        lines.push(field(p, "Optional install", &install.join(" ")));
    }
    lines.push(scope_line(state, state.connect_ui.scope, p));
    lines
}

fn handshake_line(state: &AppState, p: &UiPalette) -> Line<'static> {
    let ui = &state.connect_ui;
    if ui.acp_testing {
        return Line::styled("meh --acp test: running…", fg(p.accent_glow));
    }
    match &ui.acp_test {
        Some(result) => Line::styled(
            format!("meh --acp test: {}", clean(&describe_result(result))),
            fg(if result.ok { p.success } else { p.error }),
        ),
        None => muted(p, "meh --acp test: not run yet (press t)."),
    }
}

fn app_list(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    state
        .connect
        .apps
        .iter()
        .map(|entry| {
            let status = if entry.settings_path.is_none() {
                Span::styled("manual", fg(p.text_muted))
            } else if entry.configured() {
                Span::styled("✓ set up", fg(p.success))
            } else {
                Span::styled("not set up", fg(p.text_muted))
            };
            Line::from(vec![
                Span::styled(
                    format!("{:<17}", entry.app.display_name()),
                    fg(p.text_primary),
                ),
                Span::styled(format!("{:<15}", entry.app.link().label()), fg(p.accent)),
                status,
            ])
        })
        .collect()
}

fn app_detail(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    let Some(entry) = state.connect.apps.get(state.connect_ui.selected) else {
        return vec![muted(p, "Loading app status…")];
    };
    let app = entry.app;
    let binary = &state.connect.binary_path;
    let launch = std::iter::once(binary.as_str())
        .chain(app.link().args().iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    let mut lines = vec![
        heading(p, app.display_name()),
        Line::raw(app.summary()),
        Line::raw(""),
        field(p, "Runs meh as", app.link().label()),
        field(p, "Launch", &launch),
    ];
    match &entry.settings_path {
        Some(path) => {
            lines.push(field(p, "Settings", path));
            lines.push(match &entry.configured_command {
                Some(command) if command == binary => {
                    Line::styled("✓ Set up · d removes it", fg(p.success))
                }
                Some(command) => Line::styled(
                    format!(
                        "Set up with another binary ({}) · Enter points it here",
                        clean(command)
                    ),
                    fg(p.warning),
                ),
                None => muted(
                    p,
                    "Not set up · Enter writes it (keeps other settings, writes a .bak).",
                ),
            });
        }
        None => {
            if let Some(steps) = app.manual_steps() {
                lines.push(Line::styled(steps, fg(p.warning)));
            }
        }
    }
    if app.link() == AppLink::Acp {
        lines.push(handshake_line(state, p));
    }
    lines.push(Line::raw(""));
    lines.push(heading(
        p,
        if entry.settings_path.is_some() {
            "Settings entry (c posts it to the timeline)"
        } else {
            "Values to enter (c posts them to the timeline)"
        },
    ));
    lines.extend(entry.snippet.lines().map(|line| Line::raw(clean(line))));
    lines
}

fn agent_list(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    state
        .connect
        .agents
        .iter()
        .map(|agent| {
            Line::from(vec![
                Span::styled(format!("{}  ", clean(&agent.id)), fg(p.text_primary)),
                Span::styled(clean(&agent.command), fg(p.text_muted)),
                Span::styled(
                    if agent.enabled { "" } else { "  (disabled)" },
                    fg(p.warning),
                ),
            ])
        })
        .collect()
}

fn agent_detail(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    let about = [
        muted(
            p,
            "ACP agents are other coding agents that Meow Harness drives as providers;",
        ),
        muted(
            p,
            "pick them with /model. Example: id `opencode`, command `opencode acp`.",
        ),
    ];
    let Some(agent) = state.connect.agents.get(state.connect_ui.selected) else {
        return about.to_vec();
    };
    let mut lines = vec![
        heading(p, clean(&agent.display_name)),
        field(p, "Id", &agent.id),
        field(p, "Command", &agent.command),
        field(p, "Args", &agent.args.join(" ")),
        field(p, "Enabled", if agent.enabled { "yes" } else { "no" }),
        Line::raw(""),
    ];
    lines.extend(about);
    lines
}

fn mode_badge(mode: RemoteAccessMode, p: &UiPalette) -> Span<'static> {
    let color = match mode {
        RemoteAccessMode::Allow => p.warning,
        RemoteAccessMode::ReadOnly => p.success,
        RemoteAccessMode::Ask => p.accent,
    };
    Span::styled(format!("[{}]", mode.label()), fg(color))
}

fn remote_status(state: &AppState, id: &str, p: &UiPalette) -> Span<'static> {
    let ui = &state.connect_ui;
    if ui.remote_testing.contains(id) {
        return Span::styled("testing…", fg(p.accent_glow));
    }
    match ui.remote_tests.get(id) {
        Some(result) if result.ok => Span::styled("✓", fg(p.success)),
        Some(_) => Span::styled("✗", fg(p.error)),
        None => Span::styled("untested", fg(p.text_muted)),
    }
}

fn remote_list(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    state
        .connect
        .remotes
        .iter()
        .map(|remote| {
            Line::from(vec![
                Span::styled(format!("{} ", clean(&remote.id)), fg(p.text_primary)),
                mode_badge(remote.access_mode, p),
                Span::styled(
                    if remote.enabled {
                        " enabled "
                    } else {
                        " disabled "
                    },
                    fg(p.text_muted),
                ),
                remote_status(state, &remote.id, p),
            ])
        })
        .collect()
}

fn remote_detail(state: &AppState, p: &UiPalette) -> Vec<Line<'static>> {
    let remotes = &state.connect.remotes;
    let index = state
        .connect_ui
        .selected
        .min(remotes.len().saturating_sub(1));
    let Some(remote) = remotes.get(index) else {
        let mut lines = vec![muted(
            p,
            "SSH/VPS hosts the agent may reach via remote_exec.",
        )];
        lines.extend(remote_notes(p));
        return lines;
    };
    let identity = remote.identity_file.as_ref().map_or_else(
        || "default (ssh agent/config)".into(),
        |path| path.display().to_string(),
    );
    let mut lines = vec![
        heading(p, clean(&remote.id)),
        field(p, "Target", &remote.display_target()),
        Line::from(vec![
            Span::styled("Mode: ", fg(p.text_muted)),
            mode_badge(remote.access_mode, p),
        ]),
        Line::raw(remote.access_mode.description()),
    ];
    if state.connect_ui.remote_testing.contains(&remote.id) {
        lines.push(Line::styled("Last test: testing…", fg(p.accent_glow)));
    } else if let Some(result) = state.connect_ui.remote_tests.get(&remote.id) {
        lines.push(Line::styled(
            format!("Last test: {}", clean(&describe_result(result))),
            fg(if result.ok { p.success } else { p.error }),
        ));
    }
    lines.extend([
        field(p, "Identity", &identity),
        field(
            p,
            "Working dir",
            remote.working_dir.as_deref().unwrap_or("(login directory)"),
        ),
        field(p, "Strict host key", strict_label(remote)),
    ]);
    if let Some(description) = &remote.description {
        lines.push(field(p, "Description", description));
    }
    lines.extend(remote_notes(p));
    lines
}

fn strict_label(remote: &RemoteHostConfig) -> &'static str {
    if remote.strict_host_key_checking {
        "yes"
    } else {
        "accept-new"
    }
}

fn remote_notes(p: &UiPalette) -> [Line<'static>; 3] {
    [
        muted(p, "• BatchMode: no password or passphrase prompts."),
        muted(p, "• The host key must already be in known_hosts."),
        muted(p, "• Ask mode always prompts, even under Full Access."),
    ]
}

struct Bar {
    title: String,
    lines: Vec<Line<'static>>,
    color: Color,
    /// Line that must stay visible when the bar is shorter than its content.
    focus: usize,
}

fn bar_content(state: &AppState, p: &UiPalette) -> Option<Bar> {
    if let Some(confirm) = &state.connect_ui.confirm {
        return Some(confirm_bar(state, confirm, p));
    }
    state
        .connect_ui
        .form
        .as_ref()
        .map(|form| form_bar(state, form, p))
}

fn form_bar(state: &AppState, form: &ConnectForm, p: &UiPalette) -> Bar {
    let title = match form.kind {
        FormKind::McpCustom => format!(
            " Custom MCP ({}) · Enter save · Esc discard ",
            state.connect_ui.scope.label()
        ),
        FormKind::Agent => " ACP agent · Enter save · Esc discard ".into(),
        FormKind::Remote => " New remote · Enter save · Esc discard ".into(),
    };
    let mut lines: Vec<Line> = form
        .kind
        .labels()
        .iter()
        .zip(&form.fields)
        .enumerate()
        .map(|(index, (label, value))| {
            let active = index == form.active;
            Line::from(vec![
                Span::styled(
                    format!("{} {label}: ", if active { "›" } else { " " }),
                    fg(if active { p.accent } else { p.text_muted }),
                ),
                Span::raw(clean(value)),
                Span::styled(if active { "▏" } else { "" }, fg(p.accent)),
            ])
        })
        .collect();
    let mut focus = form.active;
    if let Some(error) = &form.error {
        focus = lines.len();
        lines.push(Line::styled(clean(error), fg(p.error)));
    } else {
        lines.push(muted(
            p,
            match form.kind {
                FormKind::Remote => "Tab/↑/↓ fields · mode: ask | read-only | allow",
                _ => "Tab/↑/↓ fields · arguments split on whitespace",
            },
        ));
    }
    Bar {
        title,
        lines,
        color: p.border_focused,
        focus,
    }
}

fn confirm_bar(state: &AppState, confirm: &ConnectConfirm, p: &UiPalette) -> Bar {
    let mut focus = 0;
    let lines = match confirm {
        ConnectConfirm::AddPreset {
            preset_id,
            scope,
            install,
            url,
            error,
        } => {
            let entry = mcp_connector(preset_id).unwrap_or(&MCP_CONNECTOR_CATALOG[0]);
            let command = match url {
                Some(url) => field(p, "HTTP bridge", url),
                None => field(p, "Command", &preset_command(state, entry)),
            };
            let mut lines = vec![command, scope_line(state, *scope, p)];
            if state.connect.mcp_servers.iter().any(|server| {
                server.scope == *scope && crate::connect_modal::matches_preset(server, entry)
            }) {
                lines.push(Line::styled(
                    "Already configured in this scope; this updates it.",
                    fg(p.warning),
                ));
            }
            if let Some(cmd) = entry.optional_install_cmd {
                lines.push(Line::styled(
                    format!(
                        "[{}] i: also run install: {}",
                        if *install { "x" } else { " " },
                        cmd.join(" ")
                    ),
                    fg(if *install { p.warning } else { p.text_muted }),
                ));
            }
            if entry.supports_custom_url {
                match url {
                    Some(url) => {
                        focus = lines.len();
                        lines.push(Line::from(vec![
                            Span::styled("URL: ", fg(p.accent)),
                            Span::raw(clean(url)),
                            Span::styled("▏", fg(p.accent)),
                        ]));
                        lines.push(muted(p, "Esc returns to the stdio command."));
                    }
                    None => lines.push(muted(p, "u: use a custom HTTP bridge URL")),
                }
            }
            if let Some(error) = error {
                focus = lines.len();
                lines.push(Line::styled(clean(error), fg(p.error)));
            }
            let keys = if url.is_some() {
                "Enter add"
            } else {
                "Enter/y add · Esc/n cancel"
            };
            return Bar {
                title: format!(" Add {} · {keys} ", entry.display_name),
                lines,
                color: p.warning,
                focus,
            };
        }
        ConnectConfirm::RemoveMcp { name, scope } => vec![
            Line::raw(format!("Remove MCP server '{}'?", clean(name))),
            scope_line(state, *scope, p),
        ],
        ConnectConfirm::RemoveAgent { id } => {
            vec![Line::raw(format!("Remove ACP agent '{}'?", clean(id)))]
        }
        ConnectConfirm::SetupApp {
            app,
            settings_path,
            binary_path,
            remove,
        } => {
            if *remove {
                vec![
                    Line::raw(format!("Remove Meow Harness from {}?", app.display_name())),
                    field(p, "Settings", settings_path),
                    muted(p, "Writes a .bak backup and keeps every other entry."),
                ]
            } else {
                let launch = std::iter::once(binary_path.as_str())
                    .chain(app.link().args().iter().copied())
                    .collect::<Vec<_>>()
                    .join(" ");
                vec![
                    Line::raw(format!(
                        "Set up {} to run Meow Harness as its {}?",
                        app.display_name(),
                        app.link().label()
                    )),
                    field(p, "Settings", settings_path),
                    field(p, "Launch", &launch),
                    muted(p, "Writes a .bak backup and keeps every other setting."),
                ]
            }
        }
        ConnectConfirm::RemoveRemote { id } => {
            vec![Line::raw(format!("Remove remote '{}'?", clean(id)))]
        }
        ConnectConfirm::AllowMode { target, .. } => vec![allow_warning(target, p)],
        ConnectConfirm::AddAllowRemote(remote) => {
            vec![allow_warning(&remote.display_target(), p)]
        }
    };
    Bar {
        title: " Confirm · Enter/y yes · Esc/n no ".into(),
        lines,
        color: p.warning,
        focus,
    }
}

fn allow_warning(target: &str, p: &UiPalette) -> Line<'static> {
    Line::styled(
        format!(
            "Allow lets remote_exec auto-run on {} when global permission is Full Access. Confirm?",
            clean(target)
        ),
        fg(p.warning).add_modifier(Modifier::BOLD),
    )
}
