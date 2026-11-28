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
- **ACP Server (`meh --acp`)**: Exposes `meh` over stdio ACP with session conversation history, permission approval forwarding to the ACP client, client-supplied stdio / Streamable HTTP MCP servers (legacy SSE rejected), and validated absolute additional workspace roots.

### MCP (`rmcp`)
- **MCP Client**: Merges `~/.meh/mcp.json`, `<repo>/.mcp.json`, and `<repo>/.meh/mcp.json` (`stdio` and `Streamable HTTP`). Starts servers at conversation launch and fails fast if a configured server cannot connect. All external MCP tools obey the active permission policy (`Ask Me`/`Auto Approve` prompt, `Full Access` allows, or any per-tool Advanced override on `mcp`).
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
