---
name: implement-slash-command
description: Step-by-step guide for adding a slash command and optional TUI overlay/modal in `crates/meh-tui`.
---

# Skill: Implementing a Slash Command

Use this skill when adding or extending slash commands like `/login`, `/providers`, `/history`, `/usage`, `/theme`, `/goal`, `/sessions`.

## Checklist
1. **Register Metadata**:
   - Add the command to `CommandRegistry` in `crates/meh-tui/src/commands/` with `name`, `aliases`, `summary`, `usage`, and `arg_hints`.
2. **Implement Handler**:
   - Pure parsing & dispatch in `CommandRegistry::dispatch(...)` returning a typed `CommandAction` (e.g., `OpenModal(ModalKind::Providers)`, `SetTheme(...)`, `ExecuteGoal(...)`, `SystemMessage(...)`).
3. **Render with `ThemePalette`**:
   - Never hardcode terminal colors. Use `palette.accent`, `palette.accent_soft`, `palette.surface`, `palette.border`, `palette.success`, `palette.warning`, `palette.error`, `palette.text_primary`, `palette.text_muted`.
4. **Keyboard Navigation**:
   - Support `Esc` to close modals, `Up/Down` or `j/k` to navigate lists, `Left/Right` or `h/l` for sliders/tabs, `Enter` to confirm, `/` to filter where appropriate.
5. **Tests**:
   - Add unit tests for command parsing, fuzzy autocomplete matching, and state transitions (e.g. `ratatui::backend::TestBackend` snapshot tests).
