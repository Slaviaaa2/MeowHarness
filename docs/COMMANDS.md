# Meow Harness (`meh`) — CLI & Slash Commands Reference

This document describes the implemented CLI flags, subcommands, and interactive TUI slash commands in `meh`. Run `meh --help` for the authoritative parser output.

## 1. Binary Invocation (`meh`)

```text
meh [OPTIONS] [PROMPT]... [COMMAND]
```

### Top-Level Options
- `-p, --print` — Non-interactive print mode (run prompt once and exit).
- `--provider <PROVIDER>` — Override active provider ID.
- `--model <MODEL>` — Override active model ID.
- `--permission-mode <ask|auto-edit|plan|full-auto>` — Override the default tool permission mode (also accepts `auto_edit` and `full_auto`; applies to TUI, `-p`, `--acp`, and `meh goal`).
- `--output-format <text|json>` — Output format for `-p`/`--print` mode (default: `text`; `json` prints `{"provider","model","text","usage"}`).
- `--acp` — Run `meh` as an Agent Client Protocol (ACP) server over stdio.
- `-h, --help` — Print help.
- `-V, --version` — Print version.

### CLI Subcommands
- `meh login [KIND]` — Register or authenticate a provider. Currently `meh login chatgpt` (or `chatgpt_oauth`) runs the browser OAuth sign-in flow via a local loopback callback and stores credentials in the `CredentialStore` (creating provider ID `chatgpt`). Other provider templates are configured via `/login` in the TUI.
- `meh providers [--json]` — Probe enabled providers, compute startup recovery state against the previous session snapshot, and list available models when reachable (offline providers are reported without failing the command). `--json` outputs an array with fields: `id`, `display_name`, `kind`, `enabled`, `default_model`, `status`, `startup_state`, `models`, `error`.
- `meh usage [--provider <ID>]` — Live probe of enabled providers (or a single `--provider <ID>`), restoring inference limits from the last session snapshot, persisting statuses and reset/recovery events to SQLite, and updating the snapshot. Displays status, startup recovery state (`Ready`, `RecoveredSinceLastSession`, `StillRateLimited`, `NewlyRateLimited`, `NeedsAttention`), quota windows (`% used` and reset countdown), and eligible reset tickets, or `no live quota data (provider exposes no quota headers/endpoint)` when none are exposed.
- `meh usage --logs [--provider <ID>]` — Print recorded reset event logs from SQLite (optionally filtered by `--provider`). Cannot be combined with `--record-ticket`.
- `meh usage --record-ticket <PROVIDER> --ticket-label <LABEL> [--note <TEXT>]` — Record a reset ticket already used outside `meh`. This records the user's report only; it does not call a provider's reset-ticket API or trigger a reset.
- `meh usage --use-ticket <PROVIDER> --ticket-id <ID> --yes` — Redeem a reset ticket. `--yes` is required; this conflicts with `--logs` and `--record-ticket`. Redemption records a `ManualTicket` event in `history.db` and prints updated quota windows.
- `meh history [--provider <ID>] [--days <N>]` — Print token usage totals (input, output, cache read/write, reasoning, estimated cost), breakdowns by provider and model, and recent sessions. `--days` requires `N >= 1`.
- `meh sessions [list]` — List currently running `meh` sessions discovered via local IPC (Unix sockets on Unix, named pipes on Windows).
- `meh sessions send <ID> <TEXT>...` — Send a text message to a running `meh` session.
- `meh sessions handoff <ID> --summary <SUMMARY> [--file <PATH>]...` — Send a structured handoff to a running `meh` session. `--file` may be repeated; paths are passed as references only (files are not transferred or executed).
- `meh goal <OBJECTIVE> --verify <COMMAND>` — Run an autonomous goal loop and mark it complete only when the verification command succeeds (retries failed verification up to ten times, pauses for rate limits, and resumes on detected recovery).
- `meh goal --resume <UUID>` — Resume a saved goal in the current project using its saved verification command (completed goals are not rerun, and concurrent runs of the same goal are refused).
- `meh mcp list` — List merged external MCP servers from `~/.meh/mcp.json`, `.mcp.json`, and `.meh/mcp.json` with transport and redacted targets (stdio shows argument count and env var names only; HTTP strips URL userinfo/query/fragment and redacts header values).
- `meh mcp serve [--http [--bind <ADDR>]] [--allow-spawn] [--allow-session-send]` — Serve `meh` as an MCP server over stdio by default, or Streamable HTTP on loopback when `--http` is passed (default bind `127.0.0.1:3000`; legacy SSE is not supported). Status, usage, and goal tools are read-only; `--allow-spawn` opts in to subagent execution and `--allow-session-send` opts in to local session messaging for the lifetime of the server process.

---

## 2. ACP & MCP Runtime Behavior

- `--acp` serves `meh` over stdio using the configured default provider and model. OpenAI-compatible, Anthropic-compatible, Grok, Gemini, and ChatGPT providers retain conversation history within each ACP session and enforce the configured tool permission policy.
- When tool approval is required, the ACP client receives a one-time allow/reject request; `plan` mode denies file-mutating/command changes. Nested ACP-provider requests are forwarded only during an active turn and never grant persistent permissions.
- Client-supplied stdio MCP servers are started in the session working directory and their tools follow the same permission policy. Client-supplied Streamable HTTP MCP servers are supported with session-only headers; legacy SSE MCP servers are rejected.
- Additional ACP workspace directories must be absolute existing directories; relative paths remain anchored at the session working directory. File permissions apply, and shell/agent subprocesses are not OS-sandboxed.

---

## 3. Interactive TUI Slash Commands

All built-in slash commands are live in the TUI:

| Command | Aliases | Description |
| --- | --- | --- |
| `/login` | `/add-provider`, `/auth` | Open the 9-template provider onboarding wizard (secrets stored in `CredentialStore`, never `config.toml`) |
| `/providers` | `/p` | Open provider list with status, startup recovery flags, and model selector |
| `/usage` | `/u`, `/limits` | Open usage/quota dashboard and reset event logs |
| `/usage record-ticket <provider> <label> [note]` | — | Record a ticket already used externally; does not trigger a reset |
| `/history` | `/stats`, `/tokens` | View token totals, provider/model breakdowns, and session history |
| `/theme` | `/color` | Open interactive HSL slider-bar theme customizer (default: Sakura Pink) |
| `/goal <objective> --verify <cmd>` | `/g` | Start an autonomous goal loop with verification & rate-limit failover |
| `/goal resume <id>` | `/g resume <id>` | Resume a saved goal in the current project |
| `/goal status` | `/g status` | List saved goals for the current project |
| `/sessions` | `/sess` | Open live sessions browser; select a session and press `m` or Enter to compose a message (flags potential same-repo edit conflicts) |
| `/agents` | `/subagents` | List enabled providers and usage for cross-provider subagents |
| `/agents run <provider-id>[:<model>] <prompt>` | `/subagents run ...` | Run a cross-provider subagent in the background and post its output to the timeline |
| `/skills [reload]` | `/sk` | List loaded skills from `~/.agents/`, `~/.meh/`, and `.meh/`, optionally reloading them |
| `/mcp` | — | List configured MCP servers (with secrets redacted) and connected tool names |
| `/acp` | — | Inspect configured ACP agents (`command`, `args`, status) and `meh --acp` info |
| `/model [<provider-id>:]<model>` | `/m` | Inspect or switch active provider/model for the current session only (not written to `config.toml`) |
| `/permissions [ask\|auto-edit\|plan\|full-auto]` | `/mode` | Inspect or switch live permission mode (also toggles ACP plan mode) |
| `/compact` | — | Summarize older conversation turns and keep recent messages (preserves user-turn boundaries so tool-call/result pairs are never split) |
| `/context` | — | Show loaded instruction files, skills, system prompt size (~tokens), conversation thread/message counts, connected MCP tool count, and permission mode |
| `/diff` | — | Show the most recent file checkpoint diff in the current conversation |
| `/undo` | — | Revert the most recent file checkpoint (with tool permission check) |
| `/clear` | — | Clear the TUI timeline and runtime conversation history |
| `/help` | `/?` | Show command reference & keybindings |
| `/quit` | `/exit`, `/q` | Save provider snapshot and exit cleanly |

### `/login` Provider Templates
The `/login` wizard provides 9 templates (navigate fields with `Tab` / arrow keys, submit with `Enter`):
1. **OpenAI compatible** — Base URL, optional API key, default model.
2. **Anthropic compatible** — Base URL, optional API key, default model.
3. **Claude CLI/SDK** — CLI command/session auth.
4. **ChatGPT OAuth** — Browser PKCE OAuth sign-in (`meh` remains responsive while awaiting the local callback).
5. **Codex CLI** — CLI command/session auth.
6. **Grok** — xAI API key and endpoint.
7. **Gemini** — API key and optional base URL (defaults to `https://generativelanguage.googleapis.com/v1beta/openai`).
8. **ACP** — Agent command required (whitespace-separated arguments allowed, e.g. `npx some-agent --acp`; no shell evaluation, so paths containing spaces are not supported), optional default model, `AuthMethod::None` (no secret stored).
9. **Custom CLI** — Command template required (uses `{{prompt}}` by default).
