# Orchestration, `/goal`, Cross-Session IPC, Skills, ACP & MCP

## 1. Skills & Instructions (`.agents` + `.meh`)

At startup and on `/skills reload`, `meh-config::skills` discovers:
- Global: `~/.agents/skills/*/SKILL.md`, `~/.claude/skills/*/SKILL.md`, `~/.meh/MEOW.md`, `~/.meh/skills/*/SKILL.md`, `~/.meh/commands/*.md`
- Project: `<repo>/AGENTS.md`, `<repo>/CLAUDE.md`, `<repo>/.meh/MEOW.md`, `<repo>/.meh/skills/*/SKILL.md`, `<repo>/.meh/commands/*.md`

`SKILL.md` files use YAML frontmatter (`name`, `description`, optional provider/model/tool hints) + Markdown body. Only metadata (`name` + `description`) is injected into the base system prompt to keep context lean.

---

## 2. Autonomous `/goal` Engine

`/goal <objective> --verify <command>` (or `meh goal ...`) creates a persistent `GoalState` in SQLite and `<repo>/.meh/goals/<id>.json` guarded by an exclusive lockfile:
- **Phases**: `Planning` → `Executing` → `Verifying` → (`RateLimitPaused` | `Completed` | `Failed`).
- **Verification**: Marks complete only when `--verify` exits `0` (retries up to 10 times on failure).
- **Rate-limit resilience**:
  - Fails over to another ready provider when `auto_failover_on_rate_limit = true`.
  - Enters `RateLimitPaused` when all eligible providers are limited, watches `ResetDetector`, and resumes automatically when `auto_resume_on_reset = true`.
- **Resume**: `meh goal --resume <UUID>` or `/goal resume <UUID>` reuses the saved verification command and refuses concurrent runs of the same goal.

---

## 3. Cross-Provider Subagents

`meh-orchestrator::SubagentSupervisor` routes subagents to any configured provider/model across `spawn`, `parallel`, and `pipeline` topologies:
- **Interactive**: `/agents run <provider-id>[:<model>] <prompt>` runs in the background, posts output to the timeline, and records token usage to SQLite against the active session.
- **Worktree isolation**: Supported CLI providers can run in detached git worktrees under `.meh/worktrees/<id>` (based on committed `HEAD`; retained for review via `created_worktrees()`). Providers that do not support working-directory selection reject isolation before creating a worktree.

---

## 4. Cross-Session IPC (`/sessions`)

Each interactive `meh` instance registers a beacon (`<id>.json`) and socket (`<id>.sock` on Unix; named pipe on Windows) in `~/.meh/sessions/`:
- Supports discovery (with dead-PID cleanup), text messages (`meh sessions send`), structured handoffs (`meh sessions handoff --summary ... --file ...`), and same-Git-repository conflict warnings (including linked worktrees).
- On Linux, paths approaching `SUN_LEN` transparently bind/connect via `/proc/self/fd/<dirfd>/<id>.sock` without changing the on-disk layout.

---

## 5. ACP & MCP (`crates/meh-protocol`)

### ACP (`agent-client-protocol`)
- **ACP Client (`ProviderKind::AcpAgent`)**: Spawns external ACP agents, forwards tool approvals (one-time only; denied in `plan` mode or outside an active turn), passes merged MCP servers, and forwards additional workspace roots only if advertised.
- **ACP Server (`meh --acp`, `crates/meh-cli/src/acp/`)**: Meow Harness as an ACP agent for T3 Code, Zed, JetBrains and other clients.
  - **Session lifecycle**: `session/new`, `session/load` (history replayed with `_meta.isReplay`), `session/resume`, `session/list`, `session/close`. Every session is saved after each turn to `~/.meh/acp-sessions/<id>.json` (`0600`), so a client can reopen a thread after either side restarts. Session ids are validated before touching the store.
  - **Modes**: `default` (reads run freely; edits, shell and external tools ask the client), `plan` (read-only investigation ending in a plan; T3 Code's plan mode selects it by id), and `full-access`. The starting mode comes from `general.default_permission_mode`; per-tool `Deny` overrides apply in every mode.
  - **Selectors**: provider-grouped `model` and `effort` config options. Changing them (or the mode) never waits for a running turn; the next prompt applies them and the conversation carries over between providers.
  - **Approvals**: permission requests carry the tool card id, kind, title and — for `write_file`/`edit_file` — the proposed diff. Options are *Allow*, *Always allow … in this session* (file edits, shell commands, subagents or one MCP tool; never remote commands) and *Reject*.
  - **Tool cards**: titled cards with ACP kinds and file locations; finished edits show a full before/after diff, `todo_write` updates the session plan instead of a card, and a `usage_update` reports context use after each turn on models with a known context window.
  - **Cancellation**: `session/cancel` is answered with `cancelled` immediately; the running foreground shell command is killed and MCP calls are abandoned while the worker winds down.
  - **Client context**: the client's name (from `clientInfo`) and any `systemPrompt` (`append` mode) or T3 Code `<t3_code_orchestration_instructions>` block go into the session's system prompt and are persisted, so they survive compaction and restarts. The client's own MCP servers (stdio / Streamable HTTP; legacy SSE rejected) are trusted: their tools run without approval prompts. Images are replaced by a note instead of failing the turn.

### Harness (what the model is told)
- **System prompt** (`meh-orchestrator::prompt::system_prompt`): environment, workflow (investigate → `todo_write` checklist → focused `edit_file` changes → verify with the project's checks), tool-use and safety rules, plan-mode rules, the ACP client section, client instructions, MCP server `instructions`, then project instructions and skills.
- **Tools** (`ToolEngine::available_definitions`): `read_file` returns `cat -n`-numbered lines; `edit_file` supports `replace_all` and tolerates copied line-number prefixes and CRLF files; `grep` takes a regex with `include` globs, `case_insensitive`, `literal` and a file or directory `path`; `glob` skips `.git`/`node_modules`/`target`. Tools without a backing service (UI style sink, remotes, subagents, secret prompts) are not offered.
- **MCP tools** keep the server's own names (`send_to_user`), falling back to `mcp__<server>__<tool>` only for invalid or clashing names, so instructions that mention a tool by name work.
- **Context window**: older tool outputs and tool-call arguments are shortened, then the oldest exchanges dropped, before a request would exceed ~70% of the model's context window (`meh-orchestrator::context`); a provider "context length exceeded" error triggers compaction and a retry.

### MCP (`rmcp`)
- **MCP Client**: Merges `~/.meh/mcp.json`, `<repo>/.mcp.json`, and `<repo>/.meh/mcp.json` (`stdio` and `Streamable HTTP`). Starts servers concurrently at conversation launch; a server that cannot connect is skipped and reported (TUI reconnect message, ACP notice or first-turn note) instead of failing the session. Server `instructions` are added to the system prompt. All external MCP tools obey the active permission policy (`Ask Me`/`Auto Approve` prompt, `Full Access` allows, or any per-tool Advanced override on `mcp`).
- **MCP Server (`meh mcp serve`)**: Serves stdio (default) or loopback Streamable HTTP (`--http [--bind ADDR]`). Exposes `meh_providers_status`, `meh_usage_summary`, `meh_goal_status` (read-only), plus `meh_spawn_subagent` (`--allow-spawn`) and `meh_session_send` (`--allow-session-send`).

---

## 6. Permissions & Zero-Exposure Secret Vault

- **Permissions (`/permissions`)**:
  - **Standard tab**: 3 base modes — **Ask Me** (`ask`), **Auto Approve** (`auto_approve`, auto-allows workspace edits), and **Full Access** (`full_access`). Legacy aliases (`auto-edit`, `full-auto`, `plan`) remain supported.
  - **Advanced tab**: Per-tool overrides (`Inherit` / `Allow` / `Ask` / `Deny`) layered over the base mode for `read_file`, `glob`, `grep`, `write_file`, `edit_file`, `shell`, `mcp`, and `acp`, persisted in `[permissions]` of `config.toml`.
- **Zero-Exposure Secrets (`/secrets` & `request_secret`)**:
  - Agents can call the built-in `request_secret` tool (`name`, `prompt`, `delivery`: `env` | `file`, `scope`: `once` | `session` | `persistent`).
  - The TUI opens a masked prompt where the user controls retention scope and delivery mode; the plaintext value is never returned to the agent, logged, or stored in `config.toml`.
  - `shell` commands receive only child-process env bindings (`MEH_SECRET_<NAME>` or a `0600` temp file path in `MEH_SECRET_FILE_<NAME>` suitable for `sudo -S -p '' <cmd> < "$MEH_SECRET_FILE_..."`). Temp files are zeroized on drop, `once` secrets expire immediately after the next shell call, and all active secret values are redacted (`[REDACTED]`) from command stdout/stderr.
