use crate::{theme::UiPalette, view, ActiveModal, AppState};
use crossterm::event::KeyCode;
use meh_config::{setting_specs, ConfigScope, SettingCategory, SettingKind, SettingSpec};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};

#[derive(Default)]
pub(crate) struct ConfigModal {
    tab: usize,
    row: usize,
    scope: ConfigScope,
    edit: Option<String>,
    notice: String,
}

fn rows(tab: usize) -> Vec<&'static SettingSpec> {
    setting_specs()
        .iter()
        .filter(|s| s.category == SettingCategory::ALL[tab])
        .collect()
}

/// The value being edited, when the selected setting takes free text.
pub(crate) fn text_field(state: &mut AppState) -> Option<&mut String> {
    let modal = &mut state.config_modal;
    let spec = rows(modal.tab).get(modal.row).copied()?;
    let text = matches!(
        spec.kind,
        SettingKind::OptionalString | SettingKind::Text | SettingKind::StringList
    ) && spec.choices().is_empty();
    modal.edit.as_mut().filter(|_| text)
}

pub(crate) fn handle_key(state: &mut AppState, key: KeyCode) {
    let modal = &mut state.config_modal;
    let entries = rows(modal.tab);
    let Some(spec) = entries.get(modal.row).copied() else {
        return;
    };
    if let Some(buffer) = &mut modal.edit {
        match key {
            KeyCode::Esc => modal.edit = None,
            KeyCode::Enter => {
                let value = buffer.clone();
                let mut candidate = state.config.clone();
                if let Err(error) = candidate.set_setting(spec.key, &value) {
                    state.config_modal.notice = error.to_string();
                    return;
                }
                let scope = state.config_modal.scope;
                let result = state.persist_config_setting(scope, spec.key, Some(&value));
                if result.starts_with(&format!("{} =", spec.key)) {
                    state.config_modal.edit = None;
                    state.config_modal.notice = format!("{result} ({})", scope.label());
                } else {
                    state.config_modal.notice = result;
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
                if !spec.choices().is_empty() =>
            {
                let choices = spec.choices();
                let index = choices.iter().position(|v| *v == buffer).unwrap_or(0);
                let next = if matches!(key, KeyCode::Left | KeyCode::Up) {
                    (index + choices.len() - 1) % choices.len()
                } else {
                    (index + 1) % choices.len()
                };
                *buffer = choices[next].to_string();
            }
            KeyCode::Left | KeyCode::Right if matches!(spec.kind, SettingKind::Integer { .. }) => {
                if let SettingKind::Integer { min, max } = spec.kind {
                    let n = buffer.parse::<u64>().unwrap_or(min);
                    *buffer = if key == KeyCode::Left {
                        n.saturating_sub(1).clamp(min, max)
                    } else {
                        n.saturating_add(1).clamp(min, max)
                    }
                    .to_string();
                }
            }
            KeyCode::Backspace
                if matches!(
                    spec.kind,
                    SettingKind::Integer { .. }
                        | SettingKind::OptionalString
                        | SettingKind::Text
                        | SettingKind::StringList
                ) =>
            {
                buffer.pop();
            }
            KeyCode::Char(c)
                if matches!(
                    spec.kind,
                    SettingKind::OptionalString | SettingKind::Text | SettingKind::StringList
                ) || (matches!(spec.kind, SettingKind::Integer { .. })
                    && c.is_ascii_digit()) =>
            {
                buffer.push(c)
            }
            _ => {}
        }
        return;
    }
    match key {
        KeyCode::Esc => state.modal = ActiveModal::None,
        KeyCode::Left | KeyCode::BackTab => {
            modal.tab = (modal.tab + SettingCategory::ALL.len() - 1) % SettingCategory::ALL.len();
            modal.row = 0;
        }
        KeyCode::Right | KeyCode::Tab => {
            modal.tab = (modal.tab + 1) % SettingCategory::ALL.len();
            modal.row = 0;
        }
        KeyCode::Up | KeyCode::Char('k') => modal.row = modal.row.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => modal.row = (modal.row + 1).min(entries.len() - 1),
        KeyCode::Enter => modal.edit = Some(state.config.get_setting(spec.key).unwrap_or_default()),
        KeyCode::Char('s') => {
            if state.project_root.is_some() {
                modal.scope = modal.scope.toggle();
            } else {
                modal.notice = "Project scope unavailable (no project root)".into();
            }
        }
        KeyCode::Char('r') => {
            let scope = modal.scope;
            let result = state.persist_config_setting(scope, spec.key, None);
            state.config_modal.notice = format!("{result} ({})", scope.label());
        }
        _ => {}
    }
}

pub(crate) fn draw(frame: &mut Frame, state: &AppState, palette: &UiPalette) {
    let area = view::centered(
        frame.area().width.saturating_sub(2).min(100),
        frame.area().height.saturating_sub(2).min(30),
        frame.area(),
    );
    frame.render_widget(Clear, area);
    let block = view::popup_panel(&state.config.theme, " Config ", palette);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let modal = &state.config_modal;
    let entries = rows(modal.tab);
    let tabs = SettingCategory::ALL
        .iter()
        .enumerate()
        .flat_map(|(i, c)| {
            [
                Span::styled(
                    format!("{} ", c.label()),
                    Style::default()
                        .fg(if i == modal.tab {
                            palette.accent
                        } else {
                            palette.text_muted
                        })
                        .add_modifier(if i == modal.tab {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::raw(" "),
            ]
        })
        .collect::<Vec<_>>();
    let mut lines = vec![
        Line::from(tabs),
        Line::from(format!(
            "Scope: {}",
            if modal.scope == ConfigScope::Global {
                "Global"
            } else {
                "Project"
            }
        )),
    ];
    let visible = (inner.height as usize).saturating_sub(7).max(1);
    let start = view::scroll_window(modal.row, entries.len(), visible) as usize;
    for (index, spec) in entries.iter().enumerate().skip(start).take(visible) {
        let value = state.config.get_setting(spec.key).unwrap_or_default();
        let marker = if value != spec.default_value() {
            "*"
        } else {
            " "
        };
        let text = if index == modal.row {
            if let Some(edit) = &modal.edit {
                let choices = spec.choices();
                if choices.is_empty() {
                    format!("✎ {}  {}", spec.field(), edit)
                } else {
                    format!(
                        "✎ {}  {}",
                        spec.field(),
                        choices
                            .iter()
                            .map(|c| if *c == edit {
                                format!("[{c}]")
                            } else {
                                c.to_string()
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                }
            } else {
                format!(">{marker} {}  {value}", spec.field())
            }
        } else {
            format!(" {marker} {}  {value}", spec.field())
        };
        lines.push(Line::styled(
            text,
            Style::default().fg(if index == modal.row {
                palette.accent
            } else {
                palette.text_primary
            }),
        ));
    }
    if let Some(spec) = entries.get(modal.row) {
        lines.push(Line::from(spec.description));
        lines.push(Line::from(format!(
            "Default: {} · {}",
            spec.default_value(),
            spec.kind.describe()
        )));
    }
    lines.push(Line::from(modal.notice.clone()));
    lines.push(Line::from(
        "←→ tabs · ↑↓ select · Enter edit · r reset · s scope · Esc close",
    ));
    lines.push(Line::from(
        "See also: /theme /permissions /providers /secrets",
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn edits_scope_reset_and_render() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new(meh_config::AppConfig::default());
        state.config_path = dir.path().join("global.toml");
        state.run_config("");
        assert_eq!(state.modal, ActiveModal::Config);
        handle_key(&mut state, KeyCode::Tab);
        assert_eq!(state.config_modal.tab, 1);
        handle_key(&mut state, KeyCode::Left);
        assert_eq!(state.config_modal.tab, 0);
        let bool_row = rows(0)
            .iter()
            .position(|s| matches!(s.kind, SettingKind::Bool))
            .unwrap();
        state.config_modal.row = bool_row;
        let spec = rows(0)[bool_row];
        let original = state.config.get_setting(spec.key).unwrap();
        handle_key(&mut state, KeyCode::Enter);
        handle_key(&mut state, KeyCode::Right);
        handle_key(&mut state, KeyCode::Esc);
        assert_eq!(state.config.get_setting(spec.key).unwrap(), original);
        assert!(!state.config_path.exists());
        handle_key(&mut state, KeyCode::Char('s'));
        assert!(state.config_modal.notice.contains("unavailable"));
        state.project_root = Some(dir.path().join("project"));
        std::fs::create_dir_all(state.project_root.as_ref().unwrap()).unwrap();
        handle_key(&mut state, KeyCode::Char('s'));
        handle_key(&mut state, KeyCode::Enter);
        handle_key(&mut state, KeyCode::Right);
        handle_key(&mut state, KeyCode::Enter);
        assert_ne!(state.config.get_setting(spec.key).unwrap(), original);
        assert!(state
            .project_root
            .as_ref()
            .unwrap()
            .join(".meh/config.toml")
            .exists());
        assert!(!state.config_path.exists());
        assert!(!state.dashboard.actions.is_empty());
        handle_key(&mut state, KeyCode::Char('r'));
        assert_eq!(state.config.get_setting(spec.key).unwrap(), original);
        for (w, h) in [(120, 40), (30, 8)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| draw(f, &state, &state.palette()))
                .unwrap();
            let content = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(content.contains("Config"));
        }
    }
}
