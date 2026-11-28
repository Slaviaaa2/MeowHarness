# CLI & Slash Commands Reference

Run `meh --help` or `meh <subcommand> --help` for authoritative usage.

---

## 1. CLI Options (`meh [OPTIONS] [PROMPT]... [COMMAND]`)

| Option | Description |
| --- | --- |
| `-p, --print` | Run a single prompt non-interactively and exit (interactive tool approvals are denied) |
| `--provider <ID>` | Override active provider ID |
| `--model <SPEC>` | Override active model (`<model>` or `<provider>:<model>`) |
| `--permission-mode <MODE>` | Override tool permission mode: `ask` (`ask-me`), `auto-approve` (`auto-edit`), `full-access` (`full-auto`), or legacy `plan` |
| `--output-format <FMT>` | Output format for `-p`: `text` (default) or `json` (`{"provider","model","model_ref","text","usage"}`) |
| `--acp` | Run `meh` as an Agent Client Protocol (ACP) server over stdio |
| `-h, --help` / `-V, --version` | Print help or version |

---

## 2. CLI Subcommands

### Providers & Auth
- `meh login chatgpt` — Sign in with ChatGPT via browser OAuth PKCE + loopback callback (creates provider `chatgpt`, stores credentials in OS keyring). Use `/login` in the TUI for all 9 templates.
- `meh providers [--json]` — Probe enabled providers, compare against the previous session snapshot, and list reachable models (offline providers are reported without failing).

### Usage, Reset Tickets & History
- `meh usage [--provider <ID>]` — Live-probe enabled providers (or one provider), persist statuses/recoveries, and display status, startup diff, quota windows, and eligible reset tickets.
- `meh usage --logs [--provider <ID>]` — Show recorded reset event logs from SQLite.
- `meh usage --use-ticket <PROVIDER> --ticket-id <ID> --yes` — Redeem a real provider reset ticket (`--yes` required), log a `ManualTicket` event, and print refreshed usage.
- `meh usage --record-ticket <PROVIDER> --ticket-label <LABEL> [--note <TEXT>]` — Record a ticket already used outside `meh` (does not contact the provider).
- `meh history [--provider <ID>] [--days <N>]` — Print token totals, provider/model breakdowns, and recent sessions (`N >= 1`).

### Goals, Sessions & Protocols
- `meh goal <OBJECTIVE> --verify <COMMAND>` — Run an autonomous goal loop; completes only when `--verify` succeeds (up to 10 retries, rate-limit pause & auto-resume).
- `meh goal --resume <UUID>` — Resume a saved project goal using its stored verification command.
- `meh sessions [list]` — List live local `meh` sessions discovered via IPC.
- `meh sessions send <ID> <TEXT>...` — Send a message to a running session.
- `meh sessions handoff <ID> --summary <TEXT> [--file <PATH>]...` — Send a structured handoff packet (paths are references only).
- `meh mcp list` — List merged MCP servers from `~/.meh/mcp.json`, `.mcp.json`, and `.meh/mcp.json` with secrets redacted.
- `meh mcp serve [--http [--bind <ADDR>]] [--allow-spawn] [--allow-session-send]` — Serve MCP over stdio (default) or loopback Streamable HTTP (`127.0.0.1:3000`; legacy SSE unsupported). Read-only by default; `--allow-spawn` and `--allow-session-send` opt in to mutations for the server's lifetime.

---

## 3. Interactive TUI Slash Commands

| Command | Aliases | Description |
| --- | --- | --- |
| `/login` | `/add-provider`, `/auth` | Open the 9-template provider onboarding wizard |
| `/providers` | `/p` | Browse providers, status, recovery state, and switch models |
| `/model [<provider>:]<model>` | `/m` | Open the categorized model picker (with API pricing & specs) or switch directly to `provider:model` |
| `/usage` | `/u`, `/limits` | View quota windows, reset tickets (`[r]` to redeem), and reset logs |
| `/usage record-ticket <provider> <label> [note]` | — | Log an externally used reset ticket locally |
| `/history` | `/stats`, `/tokens` | View token totals, provider/model breakdowns, and past sessions |
| `/theme [preset]` | `/color` | Open live HSL slider-bar theme customizer or apply a named preset |
| `/goal <objective> --verify <cmd>` | `/g` | Start an autonomous verified goal loop |
| `/goal resume <id>` / `/goal status` | `/g ...` | Resume or list saved project goals |
| `/sessions` | `/sess` | Inspect live `meh` sessions and send messages (warns on same-repo conflict) |
| `/agents [run <provider>[:<model>] <prompt>]` | `/subagents` | List subagent providers or run a background subagent |
| `/skills [reload]` | `/sk` | List or reload skills from `~/.agents/`, `~/.meh/`, and `.meh/` |
| `/mcp` | — | List configured MCP servers (secrets redacted) and connected tools |
| `/acp` | — | List configured ACP agents and status |
| `/permissions [ask\|auto-approve\|full-access]` | `/mode` | Open the interactive Permissions modal (**Standard** 3 modes + **Advanced** per-tool rules) or set mode directly |
| `/secrets` | `/secret`, `/vault` | Manage temporary (`once`/`session`) and `persistent` zero-exposure secrets injected into shell commands |
| `/compact` | — | Summarize older conversation turns (preserves tool-call/result pairs) |
| `/context` | — | Show loaded instruction docs, skills, prompt size, turns, and MCP tool count |
| `/diff` / `/undo` | — | Inspect or revert the latest file checkpoint |
| `/clear` | — | Clear timeline and conversation history |
| `/help` | `/?` | Interactive command launcher and keybindings reference |
| `/quit` | `/exit`, `/q` | Save provider snapshot and exit |

### `/login` Templates
1. **OpenAI compatible** — Base URL, optional API key, default model
2. **Anthropic compatible** — Base URL, optional API key, default model
3. **Claude CLI/SDK** — Local `claude` CLI session
4. **ChatGPT OAuth** — Browser PKCE OAuth sign-in (TUI stays responsive)
5. **Codex CLI** — Local `codex` CLI session
6. **Grok** — xAI API key & endpoint
7. **Gemini** — API key & optional base URL (defaults to Google's OpenAI-compatible endpoint)
8. **ACP** — Agent command (whitespace-split args; no shell quoting), optional model, `AuthMethod::None`
9. **Custom CLI** — Command template (`{{prompt}}`, `{{model}}`, `{{system_prompt}}`)
