# Orchestration, `/goal`, Cross-Session IPC, Skills, ACP & MCP Specification

## 1. Skills & Instruction Loading (`.agents` + `.meh`)

At startup and on `/skills reload`, `meh-config::skills` scans:
1. **Global `.agents`**: `~/.agents/skills/<name>/SKILL.md` (compatible with shared agent skill ecosystems).
2. **Global `.meh`**: `~/.meh/MEOW.md`, `~/.meh/skills/<name>/SKILL.md`, `~/.meh/commands/<name>.md`.
3. **Project `.meh`**: `<repo>/.meh/MEOW.md`, `<repo>/.meh/skills/<name>/SKILL.md`, `<repo>/.meh/commands/<name>.md`.
4. **Compatibility files**: `<repo>/AGENTS.md`, `<repo>/CLAUDE.md`, `~/.claude/skills/*/SKILL.md` (configurable).

### `SKILL.md` Format
- YAML frontmatter (`name`, `description`, optional `preferred_provider`, `preferred_model`, `allowed_tools`) + Markdown body.
- Only metadata (`name` + `description`) is injected into the base system prompt to keep context lean; the full body is loaded on-demand when invoked or matched.

---

## 2. Autonomous `/goal` Engine

`/goal "<objective>"` initializes a persistent `GoalState` in SQLite and `<repo>/.meh/goals/<id>.json`:
- **Phases**: `Planning` -> `Executing` -> `Verifying` -> (`RateLimitPaused` | `Completed` | `Failed`).
- **Verification**: Runs configured test/build/check command(s) or acceptance criteria before allowing completion.
- **Rate-Limit Resilience**:
  - If the active provider hits a rate limit during a `/goal` run:
    - If `auto_failover_on_rate_limit = true` and a fallback provider is `Ready`, `meh` seamlessly hands off the next step to the fallback provider (recording the switch in the goal timeline).
    - If all eligible providers are rate-limited, `/goal` enters `RateLimitPaused`, watches `ResetDetector` (including unexpected early resets!), and **automatically resumes** when capacity returns (`auto_resume_on_reset = true`).

---

## 3. Cross-Provider Subagents & Orchestration

`meh-orchestrator` supports spawning subagents where **each subagent can target a different provider & model**:
- **Example**: Coordinator on `claude-cli` (`claude-sonnet-4-5`) fans out:
  - `researcher-1` on `chatgpt-oauth` (`gpt-5.4`)
  - `scanner-2` on `local-vllm` (`qwen3-coder-32b`)
  - `reviewer-3` on `custom-anthropic` (`claude-opus-4-5`)
- **Execution Topologies**:
  - `spawn` (single background or foreground subagent)
  - `parallel` (fan-out across multiple tasks/providers, join results)
  - `pipeline` (staged output -> next subagent input)
- **Workspace Isolation**:
  - `inherit` (shared workspace, read-only or coordinated)
  - `worktree` (creates an isolated git worktree under `.meh/worktrees/<agent-id>` for safe parallel editing, then diffs/merges back).

---

## 4. Cross-Session Coordination (`/sessions`)

Each running `meh` instance registers itself in `~/.meh/sessions/`:
- `<session-id>.json`: `{ session_id, pid, cwd, git_branch, active_provider, active_model, current_goal, status, started_at, last_heartbeat }`
- `<session-id>.sock`: Unix domain socket (Linux/macOS; named pipe on Windows) serving newline-delimited JSON-RPC messages:
  - `ping` / `status`
  - `send_message { from_session, text, priority }` (surfaces as an incoming inter-session banner/message in the target `meh` session)
  - `request_handoff { summary, files }`
  - `list_locks` (warns if another live `meh` session is actively editing the same repo/worktree)
- Stale PIDs are automatically garbage-collected when inspecting `/sessions`.

---

## 5. ACP & MCP Integration (`crates/meh-protocol`)

### 5.1 ACP (Agent Client Protocol) via `agent-client-protocol`
- **As ACP Client**: Register any ACP-compliant CLI (`claude-code-acp`, `codex-acp`, `gemini --acp`, etc.) via `/login` as `ProviderKind::AcpAgent`. `meh` manages its session lifecycle, streaming updates, tool approval forwarding, and MCP server attachment (`agent-client-protocol-rmcp`).
- **As ACP Server (`meh --acp`)**: Exposes Meow Harness itself over stdio ACP so external editors (Zed, Neovim, T3 Code, IDEs) can drive `meh` and leverage its multi-provider routing and `.meh/` skills.

### 5.2 MCP (Model Context Protocol) via `rmcp`
- **As MCP Client**: Loads servers from `~/.meh/mcp.json` and `<repo>/.meh/mcp.json` (plus `.mcp.json` compat). Supports `stdio` and `Streamable HTTP` transports, exposing discovered tools natively in the harness tool loop. Configured servers are started when a conversation starts and retained until it ends. External tools are treated as potentially state-changing: Plan denies them, Ask and AutoEdit request approval, and FullAuto permits them. A disconnected or unavailable configured server prevents conversation startup; server descriptions and read-only hints are not trusted for authorization.
- **As MCP Server (`meh mcp serve`)**: Exposes `meh` capabilities (`meh_providers_status`, `meh_usage_summary`, `meh_spawn_subagent`, `meh_session_send`, `meh_goal_status`) so external agents can query `meh`'s provider quotas or coordinate with active `meh` sessions.

The supervisor can start supported CLI providers in detached worktrees under `.meh/worktrees/<id>`, based on the committed `HEAD`. Worktrees are retained for review, including when execution fails; `created_worktrees()` exposes their paths. Providers that cannot select a working directory reject isolation before a worktree is created. A worktree selects the process working directory and separates tracked files; it does not sandbox filesystem access or include uncommitted changes from the original checkout.
