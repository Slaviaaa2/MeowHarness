use super::*;
use crate::dashboard::DashboardAction;
use meh_core::{
    AuthMethod, ProviderConfig, ProviderKind, ShellStatus, ShellTaskInfo, SubagentRunInfo,
    SubagentStatus, TokenUsage,
};
use ratatui::{backend::TestBackend, buffer::Cell};
use std::path::PathBuf;

const VIEWPORT: Rect = Rect::new(0, 0, 100, 28);

fn app() -> AppState {
    let mut cfg = AppConfig::default();
    cfg.providers.push(ProviderConfig {
        id: "openrouter".into(),
        display_name: "OpenRouter".into(),
        kind: ProviderKind::OpenAiCompat,
        enabled: true,
        base_url: Some("https://openrouter.ai/api/v1".into()),
        default_model: Some("gpt-4o".into()),
        command: None,
        args: vec![],
        auth_method: AuthMethod::ApiKey,
        reset_ticket_supported: false,
    });
    cfg.general.default_provider = Some("openrouter".into());
    cfg.general.default_model = Some("openrouter:gpt-4o".into());
    let mut state = AppState::new(cfg);
    state.light_terminal = false;
    state
}

fn render(state: &AppState) -> String {
    let mut term = Terminal::new(TestBackend::new(VIEWPORT.width, VIEWPORT.height)).unwrap();
    term.draw(|f| draw_ui(f, state)).unwrap();
    term.backend()
        .buffer()
        .content
        .chunks(usize::from(VIEWPORT.width))
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(state: &mut AppState, code: KeyCode) {
    state.handle_key(code, KeyModifiers::NONE, VIEWPORT);
}

fn type_str(state: &mut AppState, s: &str) {
    for ch in s.chars() {
        key(state, KeyCode::Char(ch));
    }
}

fn sample_run(id: &str, status: SubagentStatus, output: &str) -> SubagentRunInfo {
    SubagentRunInfo {
        id: id.into(),
        role: "research".into(),
        provider_id: "openrouter".into(),
        model_id: "gpt-4o".into(),
        prompt: "inspect crates".into(),
        status,
        started_at_unix: 100,
        finished_at_unix: None,
        usage: TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            ..Default::default()
        },
        estimated_cost_usd: 0.0012,
        output: output.into(),
        worktree_path: None,
    }
}

fn sample_shell(id: &str, status: ShellStatus, output: &str) -> ShellTaskInfo {
    ShellTaskInfo {
        id: id.into(),
        command: "cargo test".into(),
        cwd: PathBuf::from("/tmp/repo"),
        pid: Some(4242),
        status,
        started_at_unix: 100,
        finished_at_unix: None,
        last_output_at_unix: Some(102),
        output: output.into(),
        output_truncated: false,
    }
}

#[test]
fn agents_modal_supports_two_pane_navigation_spawn_confirm_and_insert() {
    let mut state = app();
    state.handle_event(TuiEvent::SubagentsUpdated(vec![
        sample_run("sa-2", SubagentStatus::Running, ""),
        sample_run("sa-1", SubagentStatus::Completed, "all green"),
    ]));
    state.input = "/agents".into();
    state.submit_input();
    assert_eq!(state.modal, ActiveModal::Agents);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RefreshSubagents)
    );

    let view = render(&state);
    assert!(view.contains("sa-2"), "{view}");
    assert!(view.contains("Output Inspector"), "{view}");

    // Tab switches pane focus to inspector and back.
    key(&mut state, KeyCode::Tab);
    assert!(state.agents_ui.focus_inspector);
    key(&mut state, KeyCode::Left);
    assert!(!state.agents_ui.focus_inspector);

    // 2-step cancel confirmation on active sa-2: Esc cancels confirmation without queuing action.
    key(&mut state, KeyCode::Char('c'));
    let confirm_view = render(&state);
    assert!(
        confirm_view.contains("Cancel running subagent sa-2"),
        "{confirm_view}"
    );
    key(&mut state, KeyCode::Esc);
    assert!(state.agents_ui.confirm.is_none());
    assert!(state.dashboard.actions.is_empty());

    // Confirm cancel with Enter.
    key(&mut state, KeyCode::Char('c'));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::CancelSubagent { id: "sa-2".into() })
    );

    // Move down to completed sa-1, press `i` to insert result, and 2-step remove with `d`.
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Char('i'));
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::InsertSubagentResult { id: "sa-1".into() })
    );
    key(&mut state, KeyCode::Char('d'));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RemoveSubagent { id: "sa-1".into() })
    );

    // Inline spawn form `n`: prefilled with active provider:model + worker, type prompt & Enter.
    key(&mut state, KeyCode::Char('n'));
    let form_view = render(&state);
    assert!(form_view.contains("Spawn Subagent"), "{form_view}");
    type_str(&mut state, "check docs");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RunSubagent {
            provider_id: "openrouter".into(),
            model_id: Some("gpt-4o".into()),
            prompt: "check docs".into(),
            role: Some("worker".into()),
            worktree: false,
        })
    );
}

#[test]
fn shells_modal_supports_run_stdin_two_step_kill_and_remove() {
    let mut state = app();
    state.handle_event(TuiEvent::ShellsUpdated(vec![
        sample_shell("sh-2", ShellStatus::Waiting, "Continue? [y/N] "),
        sample_shell("sh-1", ShellStatus::Exited(0), "done\n"),
    ]));
    state.input = "/shells".into();
    state.submit_input();
    assert_eq!(state.modal, ActiveModal::Shells);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RefreshShells)
    );

    let view = render(&state);
    assert!(view.contains("sh-2"), "{view}");
    assert!(view.contains("Waiting"), "{view}");

    // Send stdin to waiting shell sh-2.
    key(&mut state, KeyCode::Char('i'));
    let stdin_view = render(&state);
    assert!(stdin_view.contains("Send Stdin to sh-2"), "{stdin_view}");
    type_str(&mut state, "yes");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::ShellInput {
            id: "sh-2".into(),
            input: "yes".into(),
        })
    );

    // 2-step kill confirmation: Esc aborts, Enter confirms.
    key(&mut state, KeyCode::Char('x'));
    assert!(render(&state).contains("Kill active shell sh-2"));
    key(&mut state, KeyCode::Esc);
    assert!(state.dashboard.actions.is_empty());
    key(&mut state, KeyCode::Char('x'));
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::KillShell { id: "sh-2".into() })
    );

    // Move to finished sh-1 and remove with `d`.
    key(&mut state, KeyCode::Down);
    key(&mut state, KeyCode::Char('d'));
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RemoveShell { id: "sh-1".into() })
    );

    // Inline run form `n`.
    key(&mut state, KeyCode::Char('n'));
    assert!(render(&state).contains("Run Background Shell"));
    type_str(&mut state, "echo ok");
    key(&mut state, KeyCode::Enter);
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RunShell {
            command: "echo ok".into(),
        })
    );
}

#[test]
fn live_badges_transition_toasts_bang_shortcut_and_completions_work() {
    let mut state = app();
    // Initial active snapshots trigger header & activity-bar pills.
    state.handle_event(TuiEvent::SubagentsUpdated(vec![sample_run(
        "sa-1",
        SubagentStatus::Running,
        "",
    )]));
    state.handle_event(TuiEvent::ShellsUpdated(vec![sample_shell(
        "sh-1",
        ShellStatus::Running,
        "building...\n",
    )]));
    assert!(state.has_active_background_tasks());
    let screen = render(&state);
    assert!(screen.contains("1 agent"), "{screen}");
    assert!(screen.contains("1 shell"), "{screen}");

    // Transition toasts fire on Running -> Completed and Running -> Waiting.
    state.handle_event(TuiEvent::SubagentsUpdated(vec![sample_run(
        "sa-1",
        SubagentStatus::Completed,
        "ok",
    )]));
    assert!(
        state
            .active_toast()
            .is_some_and(|t| t.title.contains("Subagent"))
            || state
                .toast_queue
                .iter()
                .any(|t| t.title.contains("Subagent"))
    );
    state.handle_event(TuiEvent::ShellsUpdated(vec![sample_shell(
        "sh-1",
        ShellStatus::Waiting,
        "Password: ",
    )]));
    assert!(
        state
            .active_toast()
            .is_some_and(|t| t.body.contains("waiting") || t.title.contains("Shell"))
            || state
                .toast_queue
                .iter()
                .any(|t| t.body.contains("waiting") || t.title.contains("Shell"))
    );

    // `! echo hi` runs inline (policy-gated by the runtime) without sending to the LLM.
    state.input = "! echo hi".into();
    state.submit_input();
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RunInlineShell {
            command: "echo hi".into(),
        })
    );
    assert!(!state.agent_busy);
    // `!& cmd` starts a background shell instead.
    state.input = "!& sleep 1".into();
    state.submit_input();
    assert_eq!(
        state.dashboard.actions.pop_front(),
        Some(DashboardAction::RunShell {
            command: "sleep 1".into(),
        })
    );
    // A bare `!` / `!&` only prints usage.
    for bare in ["!", "!&  "] {
        state.input = bare.into();
        state.submit_input();
        assert!(state.dashboard.actions.is_empty());
    }
    assert!(matches!(
        state.timeline.last(),
        Some(TimelineEntry::System(text)) if text.starts_with("Usage: !<command>")
    ));

    // Completion suggests `/shells kill sh-1` and `/agents show sa-1`.
    state.input.clear();
    state.input_cursor = 0;
    type_str(&mut state, "/shells kill ");
    assert!(state
        .completion
        .popup
        .as_ref()
        .is_some_and(|p| p.suggestions.iter().any(|i| i.label == "sh-1")));

    state.input.clear();
    state.input_cursor = 0;
    type_str(&mut state, "/agents show ");
    assert!(state
        .completion
        .popup
        .as_ref()
        .is_some_and(|p| p.suggestions.iter().any(|i| i.label == "sa-1")));
}
