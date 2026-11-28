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
- `meh providers enable <ID>` / `meh providers disable <ID>` — Enable or disable a provider across every config file that defines it.
- `meh providers set <ID> [--display-name <NAME>] [--base-url <URL>] [--default-model <MODEL>]` — Update a provider's display name (non-empty), base URL (`http://` or `https://`), or default model; passing `""` clears `--base-url` or `--default-model`.
- `meh providers remove <ID> --yes` — Remove a provider and any `general.default_provider` / `general.default_model` reference to it (`--yes` required).

### Configuration
All `meh config` keys accept either a dotted key (`keybindings.newline`) or a unique bare field name (`newline`). Secrets are never stored in or exposed via `config.toml` (use `/secrets`).
- `meh config list [--json]` — List all 26 registered settings with their effective values and source layer (`project`, `global`, or `default`).
- `meh config get <KEY>` — Print the effective value of a setting.
- `meh config set <KEY> <VALUE> [--project]` — Validate and write a setting to `~/.meh/config.toml` (or `<cwd>/.meh/config.toml` with `--project`). Booleans accept `true`/`false`, `on`/`off`, `yes`/`no`, `1`/`0`; optional strings clear on `""`, `none`, or `unset`.
- `meh config reset <KEY> [--project]` — Remove a setting override from `~/.meh/config.toml` (or `<cwd>/.meh/config.toml` with `--project`) so the default or other scope takes effect.
- `meh config path` — Show the global and project config file paths and whether each exists.
- `meh config validate` — Validate merged `~/.meh/config.toml` and `<repo>/.meh/config.toml` and report errors/warnings.

```bash
meh config list
meh config set keybindings.newline ctrl+j
meh config set general.startup_usage_check false --project
meh config reset startup_usage_check --project
meh providers set openai --display-name "OpenAI Prod" --default-model gpt-4.1
meh providers disable openai
```

### Usage, Reset Tickets & History
- `meh usage [--provider <ID>]` — Live-probe enabled providers (or one provider), persist statuses/recoveries, and display status, startup diff, quota windows, and eligible reset tickets.
- `meh usage --logs [--provider <ID>]` — Show recorded reset event logs from SQLite.
- `meh usage --use-ticket <PROVIDER> --ticket-id <ID> --yes` — Redeem a real provider reset ticket (`--yes` required), log a `ManualTicket` event, and print refreshed usage.
- `meh usage --record-ticket <PROVIDER> --ticket-label <LABEL> [--note <TEXT>]` — Record a ticket already used outside `meh` (does not contact the provider).
- `meh history [--provider <ID>] [--days <N>]` — Print token totals, provider/model breakdowns, and recent sessions (`N >= 1`).

### Web Search
- `meh search [OPTIONS] <QUERY>...` — Search the web from the command line (see [Web Search](#5-web-search)).
- `meh search auth <tavily|brave|exa|rustxng> [--stdin | --clear]` — Store or remove a search API key/token in the OS credential store.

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
| `/search [options] <query...>` | `/web`, `/ws` | Search the web in the background and show results in the timeline (see [Web Search](#5-web-search)) |
| `/mcp` | — | List configured MCP servers (secrets redacted) and connected tools |
| `/acp` | — | List configured ACP agents and status |
| `/permissions [ask\|auto-approve\|full-access]` | `/mode` | Open the interactive Permissions modal (**Standard** 3 modes + **Advanced** per-tool rules; `←`/`→` switch tabs, `Enter` edits a tool rule) or set mode directly |
| `/secrets` | `/secret`, `/vault` | Manage temporary (`once`/`session`) and `persistent` zero-exposure secrets injected into shell commands |
| `/config [list\|get <key>\|set <key> <value>\|reset <key>\|validate]` | `/settings`, `/cfg` | Open the interactive Config modal, or inspect/edit/reset/validate settings with autocomplete (subcommand `set`/`reset` writes to global scope; use `s` in the modal for project scope) |
| `/reload [validate]` | `/reload-config` | Validate and live-reload `config.toml` (global + project); periodic validation & auto-reload configured via `general.config_watch_interval_secs` and `general.auto_reload_config` |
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

---

## 4. TUI Keybindings, Composer & Config Options

### Composer & Running-Agent Controls
- **Submit / Queue**: `Enter` sends your prompt when idle, or queues a follow-up prompt when the agent is busy (auto-dispatched once the current turn finishes).
- **Force-send (Steer)**: `Ctrl+S` (configurable via `[keybindings].steer_send`) interrupts an in-flight turn and immediately sends the composer text.
- **Interrupt**: `Esc` interrupts a running agent turn (and restores any queued follow-up text into the composer); when idle, `Esc` closes the active modal or autocomplete popup.
- **Newline (Multiline Composer)**: `Alt+Enter` by default (configurable via `[keybindings].newline`: `alt+enter`, `shift+enter`, `ctrl+enter`, `ctrl+j`), plus `Shift+Enter`, `Ctrl+J`, trailing `\` + `Enter`, and bracketed paste. The input box auto-expands up to 8 rows.
- **Input History & Readline Shortcuts**: `↑` / `↓` move between lines inside multiline text and browse prior prompts at the top/bottom boundary; `Ctrl+A` / `Ctrl+E` (line start/end), `Ctrl+U` / `Ctrl+K` (kill before/after cursor), `Ctrl+W` (delete word), `Ctrl+L` (clear timeline), `Ctrl+C` (clears input → interrupts busy agent → exits when idle & empty).
- **Consistent 2-Step Modal Navigation**: In tabbed or multi-pane modals (`/config`, `/permissions`, `/providers`), `←` / `→` / `Tab` always navigate between tabs/panes, `↑` / `↓` move inside the focused list, `Enter` enters edit/selection mode and confirms, and `Esc` discards only the current edit or steps back one level.

### Modal Keybindings (`/config` & `/providers`)
Edits made in `/config` and `/providers` sync immediately to the running session (permission policy, config watcher interval, and provider adapters are rebuilt without losing conversation history). Secrets are never exposed via `/config` or `meh config` (use `/secrets`).

| Modal | Key | Action |
| --- | --- | --- |
| `/config` (list) | `←` / `→` / `Tab` / `Shift+Tab` | Switch category tab (`General`, `Keybindings`, `Skills`, `Sessions`, `Orchestration`, `Web Search`) |
| `/config` (list) | `↑` / `↓` (`k` / `j`) | Select setting row |
| `/config` (list) | `Enter` | Enter edit mode for the selected setting |
| `/config` (list) | `r` | Reset selected setting in the active scope (removes override) |
| `/config` (list) | `s` | Toggle persistence scope (`Global` ↔ `Project`) |
| `/config` (list) | `Esc` | Close the Config modal |
| `/config` (edit) | `←` / `→` (or `↑` / `↓` for bool/enum) | Cycle Bool/Enum choice chips, or step Integer values by 1 |
| `/config` (edit) | `Enter` / `Esc` | Confirm and save edit (`Enter`), or discard edit (`Esc`) |
| `/providers` (Providers pane) | `←` / `→` / `Tab` | Switch between Providers and Models panes |
| `/providers` (Providers pane) | `e` | Edit Display name, Base URL, or Default model (`Tab`/`↓` & `Shift+Tab`/`↑` switch fields, `Enter` saves, `Esc` cancels) |
| `/providers` (Providers pane) | `t` | Toggle provider enabled/disabled |
| `/providers` (Providers pane) | `d` | Delete provider (2-step confirm: `d` or `Enter` confirms, `Esc` cancels) |
| `/providers` (Providers pane) | `a` | Add a new provider via `/login` |

### Config Keys (`~/.meh/config.toml` / `<repo>/.meh/config.toml`)
Every key below is editable via `meh config set <KEY> <VALUE>` or `/config` (unique bare field names such as `newline` are also accepted).

| Key | Kind / Allowed Values | Default | Description |
| --- | --- | --- | --- |
| `general.default_provider` | OptionalString (`""` / `none` / `unset` clears) | unset | Default provider ID |
| `general.default_model` | OptionalString (`<provider_id>:<model_id>`) | unset | Default model reference |
| `general.default_permission_mode` | Enum: `ask`, `auto_approve`, `full_access`, `plan` | `ask` | Default tool permission mode |
| `general.startup_usage_check` | Bool (`true` / `false`) | `true` | Check provider usage at startup |
| `general.live_recovery_polling_secs` | Integer `1..=3600` | `30` | Live recovery polling interval (seconds) |
| `general.config_watch_interval_secs` | Integer `0..=3600` | `15` | Config watch interval in seconds (`0` disables) |
| `general.auto_reload_config` | Bool (`true` / `false`) | `true` | Reload valid configuration changes automatically |
| `keybindings.newline` | Enum: `alt+enter`, `shift+enter`, `ctrl+enter`, `ctrl+j` | `alt+enter` | Composer newline binding |
| `keybindings.steer_send` | Enum: `ctrl+s`, `ctrl+enter`, `alt+s`, `shift+enter` | `ctrl+s` | Force-send (steer) binding |
| `skills.load_global_agents_dir` | Bool (`true` / `false`) | `true` | Load global `~/.agents/` directory |
| `skills.load_global_meh_dir` | Bool (`true` / `false`) | `true` | Load global `~/.meh/` skills |
| `skills.load_project_meh_dir` | Bool (`true` / `false`) | `true` | Load project `.meh/` skills |
| `skills.load_compat_files` | Bool (`true` / `false`) | `true` | Load compatibility files (`AGENTS.md`, `CLAUDE.md`, etc.) |
| `sessions.enable_cross_session_ipc` | Bool (`true` / `false`) | `true` | Enable cross-session IPC |
| `sessions.heartbeat_interval_secs` | Integer `1..=300` | `5` | Session heartbeat interval (seconds) |
| `orchestration.max_parallel_subagents` | Integer `1..=64` | `4` | Maximum parallel subagents |
| `orchestration.auto_failover_on_rate_limit` | Bool (`true` / `false`) | `true` | Fail over on rate limit |
| `orchestration.auto_resume_on_reset` | Bool (`true` / `false`) | `true` | Resume on rate-limit reset |
| `web_search.*` | See [Web Search settings](#web-search-settings-web_search) | — | Built-in web search backends and defaults |

---

## 5. Web Search

Meow Harness has one search stack with three entry points: the `meh search` CLI, the `/search` slash command, and the `web_search` agent tool.

### CLI (`meh search [OPTIONS] <QUERY>...`)

| Option | Description |
| --- | --- |
| `--provider <ID>` | `auto`, `rustxng`, `tavily`, `brave`, `exa`, `searxng`, or `duckduckgo` (default: `web_search.provider`) |
| `-n, --max-results <N>` | Number of results, `1..=20` (default: `web_search.default_max_results`) |
| `--language <CODE>` | Language code such as `en` or `ja` (default: `web_search.default_language`) |
| `--time-range <RANGE>` | `day`, `week`, `month`, or `year` |
| `--engine <ENGINE>` | RustXNG/SearXNG engine name (repeatable) |
| `--include-domain <DOMAIN>` | Only keep results from this domain or its subdomains (repeatable) |
| `--exclude-domain <DOMAIN>` | Drop results from this domain or its subdomains (repeatable) |
| `--raw` | Include page contents when the backend supports it |
| `--json` | Print the normalized response as JSON |

```bash
meh search "rust async runtime" -n 3
meh search --provider tavily --time-range week "tokio release notes"
meh search --include-domain docs.rs --include-domain rust-lang.org "pin projection"
meh search --json --provider duckduckgo "ratatui table widget"
```

- Backends differ in what they accept: `--language` applies to RustXNG, SearXNG, and Brave (DuckDuckGo only uses region codes such as `jp-jp`); `--time-range` to RustXNG, SearXNG, Tavily, and Brave; `--engine` to RustXNG and SearXNG; `--raw` to RustXNG, Tavily, and Exa. Domain filters are also applied to the returned results of every backend, so fewer than `N` results may remain.
- Use `--` to search for a query that starts with a subcommand name, for example `meh search -- auth tokens`.
- `--json` prints `query`, `provider_used`, `results`, `answer`, `attempted`, `unresponsive_engines`, and `suspended_engines`. On failure it prints `{"error", "attempted"}` and exits non-zero.

### API Keys (`meh search auth <PROVIDER>`)

`<PROVIDER>` is `tavily`, `brave`, `exa`, or `rustxng` (the optional RustXNG auth token).

```bash
meh search auth tavily                             # hidden interactive prompt
printf '%s\n' "$BRAVE_API_KEY" | meh search auth brave --stdin
meh search auth tavily --clear                     # remove the stored key
```

Keys are stored in the OS credential store under `web_search:<provider>`, never in `config.toml`. Without a stored key, `meh` reads an environment variable; a stored key takes precedence.

| Backend | Environment variable |
| --- | --- |
| Tavily | `TAVILY_API_KEY` |
| Brave | `BRAVE_API_KEY` |
| Exa | `EXA_API_KEY` |
| RustXNG (token) | `RUSTXNG_AUTH_TOKEN` |

`MEH_RUSTXNG_URL` / `RUSTXNG_URL` override `web_search.rustxng_url`, and `MEH_SEARXNG_URL` / `SEARXNG_URL` override `web_search.searxng_url` (the `MEH_` name wins).

### TUI (`/search [options] <query...>`)

Aliases: `/web`, `/ws`. Options go **before** the query; everything from the first query word on is searched as typed.

| Option | Description |
| --- | --- |
| `--provider <ID>`, `-p <ID>` | Backend, as for the CLI |
| `--max <N>`, `-n <N>` | Number of results, `1..=20` |
| `--lang <CODE>` | Language code |
| `--time <RANGE>` | `day`, `week`, `month`, or `year` |
| `--raw` | Include page contents when the backend supports it |

```text
/search rust async runtime
/web -p tavily -n 3 --time week tokio release
```

- Argument completion (`Tab` / `Enter`) offers the option names, provider ids after `--provider` / `-p`, and `day|week|month|year` after `--time`.
- The search runs in the background and does not interrupt a running agent turn. Results, or the error, appear in the timeline.
- `/search` is a user-initiated action, so no tool permission prompt appears.

### Agent Tool (`web_search`)

Agents call `web_search` with a JSON object. Only `query` is required; unknown fields are rejected.

```json
{
  "query": "rust async runtime",
  "max_results": 5,
  "provider": "auto",
  "language": "en",
  "time_range": "month",
  "engines": ["duckduckgo"],
  "include_domains": ["docs.rs"],
  "exclude_domains": ["example.com"],
  "include_raw_content": false
}
```

The permission key is `web_search`. It has **Read** access, so it is allowed by default; override it with Ask, Deny, or Allow in the `/permissions` **Advanced** tab. Output returned to the model is capped at 32 KiB, with known secrets redacted.

### Web Search Settings (`[web_search]`)

Edit these in the `/config` **Web Search** tab or with `meh config list|get|set|reset|validate`.

| Key | Kind / Allowed Values | Default | Description |
| --- | --- | --- | --- |
| `web_search.provider` | Enum: `auto`, `rustxng`, `tavily`, `brave`, `exa`, `searxng`, `duckduckgo` | `auto` | Backend used when none is requested |
| `web_search.fallback_order` | List of backend ids (comma-separated in `meh config set` and `/config`) | `rustxng,tavily,brave,exa,searxng,duckduckgo` | Order tried in `auto` mode |
| `web_search.rustxng_url` | `http://` or `https://` URL | `http://127.0.0.1:29483` | RustXNG base URL |
| `web_search.searxng_url` | OptionalString (`http://` or `https://` URL) | unset | SearXNG base URL |
| `web_search.default_max_results` | Integer `1..=20` | `5` | Default result count |
| `web_search.timeout_secs` | Integer `1..=120` | `15` | HTTP request timeout (seconds) |
| `web_search.default_language` | OptionalString | unset | Default language code |
| `web_search.include_raw_content` | Bool (`true` / `false`) | `false` | Request page contents by default |

```bash
meh config set web_search.fallback_order tavily,brave
meh config set web_search.rustxng_url http://127.0.0.1:29483
```

### Backend Selection & Fallback

- **`auto`** tries `fallback_order` from first to last, which by default starts with RustXNG. It skips unconfigured backends (Tavily, Brave, and Exa need a key; SearXNG needs a URL; DuckDuckGo needs no key), moves on when a backend returns an error, and reports `provider_used` along with every attempt.
- **An explicit provider** never falls back: if it is unconfigured or fails, the search fails.
- **RustXNG** is the preferred, self-hosted backend: [github.com/sahenjp/RustXNG](https://github.com/sahenjp/RustXNG) (mirror: [gitlab.com/sahenjp/rustxng-mirror](https://gitlab.com/sahenjp/rustxng-mirror)).
- **DuckDuckGo** is a zero-key, best-effort fallback: it reads the HTML results, then tries the Instant Answer API. It never attempts to bypass bot challenges or CAPTCHAs, so it can come back empty; configure RustXNG or an API backend for reliable results.
