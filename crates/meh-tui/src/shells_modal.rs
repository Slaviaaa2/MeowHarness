use crate::{dashboard::DashboardAction, theme::UiPalette, view, ActiveModal, AppState};
use crossterm::event::KeyCode;
use meh_core::ShellStatus;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};

#[derive(Default)]
pub(crate) struct ShellsModalState {
    pub selected: usize,
    pub focus_output: bool,
    pub output_scroll: u16,
    pub run_form: Option<String>,
    pub input_form: Option<(String, String)>,
    pub confirm_kill: Option<String>,
}

pub(crate) fn draw(f: &mut Frame, s: &AppState, p: &UiPalette) {
    let a = Rect::new(
        1,
        1,
        f.area().width.saturating_sub(2),
        f.area().height.saturating_sub(2),
    );
    f.render_widget(Clear, a);
    f.render_widget(
        Block::default().style(Style::default().fg(p.text_primary).bg(p.surface)),
        a,
    );

    let bar_height = if s.shells_ui.run_form.is_some()
        || s.shells_ui.input_form.is_some()
        || s.shells_ui.confirm_kill.is_some()
    {
        3
    } else {
        1
    };
    let [body_area, footer_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(bar_height)]).areas(a);

    let [l, r] = if body_area.width >= 72 {
        Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)])
            .areas(body_area)
    } else {
        Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body_area)
    };
    let n = s.shells_ui.selected.min(s.shells.len().saturating_sub(1));
    let rows: Vec<Line> = s
        .shells
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let fg = if i == n {
                p.accent
            } else {
                match x.status {
                    ShellStatus::Running => p.accent_glow,
                    ShellStatus::Waiting => p.warning,
                    ShellStatus::Exited(0) => p.success,
                    ShellStatus::Exited(_) => p.error,
                    ShellStatus::Killed => p.text_muted,
                }
            };
            let style = if i == n {
                Style::default().fg(fg).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(fg)
            };
            let prefix = if i == n { "› " } else { "  " };
            Line::styled(
                format!(
                    "{prefix}{} {} · {} · {}",
                    x.status.icon(),
                    x.id,
                    x.status.label(),
                    x.command.replace('\n', " ")
                ),
                style,
            )
        })
        .collect();
    let list_scroll = view::scroll_window(n, rows.len(), usize::from(l.height.saturating_sub(2)));
    f.render_widget(
        Paragraph::new(if rows.is_empty() {
            vec![Line::styled(
                "No background shells yet. Press n to run or type !<command> in the composer.",
                Style::default().fg(p.text_muted),
            )]
        } else {
            rows
        })
        .scroll((list_scroll, 0))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .style(Style::default().fg(p.text_primary).bg(p.surface))
                .border_style(Style::default().fg(if s.shells_ui.focus_output {
                    p.border
                } else {
                    p.border_focused
                }))
                .title(" Shells "),
        ),
        l,
    );
    let body = if let Some(x) = s.shells.get(n) {
        format!(
            "ID: {}\nPID: {}\nStatus: {}\nCWD: {}\nCommand: {}{}\n\n{}",
            x.id,
            x.pid.map_or("—".into(), |v| v.to_string()),
            x.status.label(),
            x.cwd.display(),
            x.command,
            if x.output_truncated {
                "\n[output truncated to latest 64 KiB]"
            } else {
                ""
            },
            if x.output.is_empty() {
                "(no output yet)"
            } else {
                &x.output
            }
        )
    } else {
        "Select a shell to inspect.".into()
    };
    f.render_widget(
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .scroll((s.shells_ui.output_scroll, 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .style(Style::default().fg(p.text_primary).bg(p.surface))
                    .border_style(Style::default().fg(if s.shells_ui.focus_output {
                        p.border_focused
                    } else {
                        p.border
                    }))
                    .title(" Output Log "),
            ),
        r,
    );

    if let Some(cmd) = &s.shells_ui.run_form {
        f.render_widget(
            Paragraph::new(format!("$ {cmd}▏"))
                .style(Style::default().fg(p.text_primary).bg(p.code_bg))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(p.border_focused))
                        .title(" Run Background Shell · Enter run · Esc cancel "),
                ),
            footer_area,
        );
    } else if let Some((id, input)) = &s.shells_ui.input_form {
        f.render_widget(
            Paragraph::new(format!("{id}> {input}▏"))
                .style(Style::default().fg(p.text_primary).bg(p.code_bg))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(p.border_focused))
                        .title(format!(" Send Stdin to {id} · Enter send · Esc cancel ")),
                ),
            footer_area,
        );
    } else if let Some(id) = &s.shells_ui.confirm_kill {
        f.render_widget(
            Paragraph::new(format!(
                "Kill active shell {id}? Press Enter or x to confirm · Esc to cancel"
            ))
            .style(Style::default().fg(p.warning).add_modifier(Modifier::BOLD))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(p.warning))
                    .title(" Confirm Kill "),
            ),
            footer_area,
        );
    } else {
        f.render_widget(
            Paragraph::new(
                " ←/→/Tab pane · ↑/↓ move/scroll · n run · i send stdin · x kill · d remove · Esc close",
            )
            .style(Style::default().fg(p.text_muted)),
            footer_area,
        );
    }
}

pub(crate) fn handle_key(s: &mut AppState, k: KeyCode) {
    let u = &mut s.shells_ui;
    if u.run_form.is_some() {
        match k {
            KeyCode::Esc => u.run_form = None,
            KeyCode::Enter => {
                let c = u.run_form.take().unwrap();
                if !c.trim().is_empty() {
                    s.dashboard
                        .actions
                        .push_back(DashboardAction::RunShell { command: c });
                }
            }
            KeyCode::Char(c) => u.run_form.as_mut().unwrap().push(c),
            KeyCode::Backspace => {
                u.run_form.as_mut().unwrap().pop();
            }
            _ => {}
        }
        return;
    }
    if u.input_form.is_some() {
        match k {
            KeyCode::Esc => u.input_form = None,
            KeyCode::Enter => {
                let (id, input) = u.input_form.take().unwrap();
                s.dashboard
                    .actions
                    .push_back(DashboardAction::ShellInput { id, input });
            }
            KeyCode::Char(c) => u.input_form.as_mut().unwrap().1.push(c),
            KeyCode::Backspace => {
                u.input_form.as_mut().unwrap().1.pop();
            }
            _ => {}
        }
        return;
    }
    if u.confirm_kill.is_some() {
        match k {
            KeyCode::Esc => u.confirm_kill = None,
            KeyCode::Enter | KeyCode::Char('k' | 'x') => {
                let id = u.confirm_kill.take().unwrap();
                s.dashboard
                    .actions
                    .push_back(DashboardAction::KillShell { id });
            }
            _ => {}
        }
        return;
    }
    match k {
        KeyCode::Esc | KeyCode::Char('q') => s.modal = ActiveModal::None,
        KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
            u.focus_output = !u.focus_output;
        }
        KeyCode::Up | KeyCode::Char('k') if u.focus_output => {
            u.output_scroll = u.output_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') if u.focus_output => {
            u.output_scroll = u.output_scroll.saturating_add(1);
        }
        KeyCode::PageUp => u.output_scroll = u.output_scroll.saturating_sub(8),
        KeyCode::PageDown => u.output_scroll = u.output_scroll.saturating_add(8),
        KeyCode::Up | KeyCode::Char('k') => {
            u.selected = u.selected.saturating_sub(1);
            u.output_scroll = 0;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            u.selected = (u.selected + 1).min(s.shells.len().saturating_sub(1));
            u.output_scroll = 0;
        }
        KeyCode::Char('n' | 'r') => u.run_form = Some(String::new()),
        KeyCode::Char('i') => {
            if let Some(x) = s.shells.get(u.selected) {
                if x.status.is_active() {
                    u.input_form = Some((x.id.clone(), String::new()));
                }
            }
        }
        KeyCode::Char('x') => {
            if let Some(x) = s.shells.get(u.selected) {
                if x.status.is_active() {
                    u.confirm_kill = Some(x.id.clone());
                }
            }
        }
        KeyCode::Char('d') => {
            if let Some(x) = s.shells.get(u.selected) {
                if !x.status.is_active() {
                    s.dashboard
                        .actions
                        .push_back(DashboardAction::RemoveShell { id: x.id.clone() });
                }
            }
        }
        _ => {}
    }
}
