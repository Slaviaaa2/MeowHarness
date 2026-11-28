use crate::{dashboard::DashboardAction, theme::UiPalette, view, ActiveModal, AppState};
use crossterm::event::KeyCode;
use meh_core::SubagentStatus;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};

#[derive(Default)]
pub(crate) struct AgentsModalState {
    pub selected: usize,
    pub focus_inspector: bool,
    pub inspector_scroll: u16,
    pub form: Option<String>,
    pub confirm: Option<(String, bool)>,
}

pub(crate) fn draw(frame: &mut Frame, state: &AppState, p: &UiPalette) {
    let area = Rect::new(
        1,
        1,
        frame.area().width.saturating_sub(2),
        frame.area().height.saturating_sub(2),
    );
    frame.render_widget(Clear, area);
    frame.render_widget(
        Block::default().style(Style::default().fg(p.text_primary).bg(p.surface)),
        area,
    );

    let bar_height = if state.agents_ui.form.is_some() || state.agents_ui.confirm.is_some() {
        3
    } else {
        1
    };
    let [body_area, footer_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(bar_height)]).areas(area);

    let [list, detail] = if body_area.width >= 72 {
        Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)])
            .areas(body_area)
    } else {
        Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body_area)
    };
    let sel = state
        .agents_ui
        .selected
        .min(state.subagents.len().saturating_sub(1));
    let rows: Vec<Line> = state
        .subagents
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let fg = if i == sel {
                p.accent
            } else {
                match r.status {
                    SubagentStatus::Running => p.accent_glow,
                    SubagentStatus::Completed => p.success,
                    SubagentStatus::Failed(_) => p.error,
                    SubagentStatus::Cancelled => p.text_muted,
                }
            };
            let style = if i == sel {
                Style::default().fg(fg).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(fg)
            };
            let prefix = if i == sel { "› " } else { "  " };
            Line::styled(
                format!(
                    "{prefix}{} {} · {} · {}:{} · {}",
                    r.status.icon(),
                    r.id,
                    r.role,
                    r.provider_id,
                    r.model_id,
                    r.prompt.replace('\n', " ")
                ),
                style,
            )
        })
        .collect();
    let lb = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(p.text_primary).bg(p.surface))
        .border_style(Style::default().fg(if state.agents_ui.focus_inspector {
            p.border
        } else {
            p.border_focused
        }))
        .title(" Runs ");
    let list_scroll =
        view::scroll_window(sel, rows.len(), usize::from(list.height.saturating_sub(2)));
    frame.render_widget(
        Paragraph::new(if rows.is_empty() {
            vec![Line::styled(
                "No subagents yet. Press n to spawn or use /agents run <provider>[:<model>] <prompt>.",
                Style::default().fg(p.text_muted),
            )]
        } else {
            rows
        })
        .scroll((list_scroll, 0))
        .block(lb),
        list,
    );
    let content = if let Some(r) = state.subagents.get(sel) {
        format!(
            "ID: {}\nStatus: {}\nRole: {}\nModel: {}:{}\nElapsed: {}\nTokens: {}\nCost: ${:.4}\nWorktree: {}\n\nPrompt\n{}\n\nOutput\n{}",
            r.id,
            r.status.label(),
            r.role,
            r.provider_id,
            r.model_id,
            meh_core::format_elapsed(meh_core::elapsed_secs(
                r.started_at_unix,
                r.finished_at_unix,
                unix_now(),
            )),
            r.usage.total(),
            r.estimated_cost_usd,
            r.worktree_path
                .as_ref()
                .map_or("—".into(), |path| path.display().to_string()),
            r.prompt,
            if r.output.is_empty() {
                "(still running; output will appear here)"
            } else {
                &r.output
            }
        )
    } else {
        "Select a run to inspect.".into()
    };
    frame.render_widget(
        Paragraph::new(content)
            .wrap(Wrap { trim: false })
            .scroll((state.agents_ui.inspector_scroll, 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .style(Style::default().fg(p.text_primary).bg(p.surface))
                    .border_style(Style::default().fg(if state.agents_ui.focus_inspector {
                        p.border_focused
                    } else {
                        p.border
                    }))
                    .title(" Output Inspector "),
            ),
        detail,
    );

    if let Some(form) = &state.agents_ui.form {
        frame.render_widget(
            Paragraph::new(format!("> {form}▏"))
                .style(Style::default().fg(p.text_primary).bg(p.code_bg))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(p.border_focused))
                        .title(" Spawn Subagent: <provider>[:<model>] <role> <prompt> · Enter run · Esc cancel "),
                ),
            footer_area,
        );
    } else if let Some((id, remove)) = &state.agents_ui.confirm {
        let prompt = if *remove {
            format!("Remove finished subagent {id}? Press Enter or d to confirm · Esc to cancel")
        } else {
            format!("Cancel running subagent {id}? Press Enter or c to confirm · Esc to cancel")
        };
        frame.render_widget(
            Paragraph::new(prompt)
                .style(Style::default().fg(p.warning).add_modifier(Modifier::BOLD))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(p.warning))
                        .title(" Confirm "),
                ),
            footer_area,
        );
    } else {
        frame.render_widget(
            Paragraph::new(
                " ←/→/Tab pane · ↑/↓ move/scroll · n spawn · c cancel · i insert · d remove · Esc close",
            )
            .style(Style::default().fg(p.text_muted)),
            footer_area,
        );
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(crate) fn handle_key(s: &mut AppState, k: KeyCode) {
    if s.agents_ui.form.is_some() {
        let u = &mut s.agents_ui;
        match k {
            KeyCode::Esc => u.form = None,
            KeyCode::Enter => {
                let v = u.form.take().unwrap();
                let mut x = v.splitn(3, ' ');
                if let (Some(m), Some(role), Some(prompt)) = (x.next(), x.next(), x.next()) {
                    if !m.trim().is_empty() && !prompt.trim().is_empty() {
                        let (p, model) = m.split_once(':').unwrap_or((m, ""));
                        s.dashboard.actions.push_back(DashboardAction::RunSubagent {
                            provider_id: p.into(),
                            model_id: (!model.is_empty()).then(|| model.into()),
                            prompt: prompt.trim().into(),
                            role: Some(role.into()),
                            worktree: false,
                        });
                    }
                }
            }
            KeyCode::Char(c) => u.form.as_mut().unwrap().push(c),
            KeyCode::Backspace => {
                u.form.as_mut().unwrap().pop();
            }
            _ => {}
        }
        return;
    }
    if s.agents_ui.confirm.is_some() {
        let u = &mut s.agents_ui;
        match k {
            KeyCode::Esc => u.confirm = None,
            KeyCode::Enter | KeyCode::Char('c' | 'd') => {
                let (id, remove) = u.confirm.take().unwrap();
                s.dashboard.actions.push_back(if remove {
                    DashboardAction::RemoveSubagent { id }
                } else {
                    DashboardAction::CancelSubagent { id }
                });
            }
            _ => {}
        }
        return;
    }
    let u = &mut s.agents_ui;
    match k {
        KeyCode::Esc | KeyCode::Char('q') => s.modal = ActiveModal::None,
        KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
            u.focus_inspector = !u.focus_inspector;
        }
        KeyCode::Up | KeyCode::Char('k') if u.focus_inspector => {
            u.inspector_scroll = u.inspector_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') if u.focus_inspector => {
            u.inspector_scroll = u.inspector_scroll.saturating_add(1);
        }
        KeyCode::PageUp => u.inspector_scroll = u.inspector_scroll.saturating_sub(8),
        KeyCode::PageDown => u.inspector_scroll = u.inspector_scroll.saturating_add(8),
        KeyCode::Up | KeyCode::Char('k') => {
            u.selected = u.selected.saturating_sub(1);
            u.inspector_scroll = 0;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            u.selected = (u.selected + 1).min(s.subagents.len().saturating_sub(1));
            u.inspector_scroll = 0;
        }
        KeyCode::Char('n' | 'a') => {
            let prefill = s
                .config
                .active_model_ref()
                .map(|m| format!("{}:{} worker ", m.provider_id, m.model_id))
                .unwrap_or_default();
            s.agents_ui.form = Some(prefill);
        }
        KeyCode::Char('c' | 'x') => {
            if let Some(r) = s.subagents.get(u.selected) {
                if r.status.is_active() {
                    u.confirm = Some((r.id.clone(), false));
                }
            }
        }
        KeyCode::Char('d') => {
            if let Some(r) = s.subagents.get(u.selected) {
                if !r.status.is_active() {
                    u.confirm = Some((r.id.clone(), true));
                }
            }
        }
        KeyCode::Char('i') => {
            if let Some(r) = s.subagents.get(u.selected) {
                if !r.output.is_empty() {
                    let id = r.id.clone();
                    s.dashboard
                        .actions
                        .push_back(DashboardAction::InsertSubagentResult { id });
                }
            }
        }
        _ => {}
    }
}
