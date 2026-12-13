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
| `--effort <LEVEL>` | Override reasoning / thinking effort level: `auto`, `low`, `medium`, `high`, `max` (`xhigh`) |
| `--cli-tool-mode <MODE>` | Override CLI-backed provider tool mode (alias `--cli-tools`): `native` (CLI native tools), `hybrid` (CLI native tools + `meh` MCP servers), or `meh_only` (`meh` MCP servers only) |
| `--output-format <FMT>` | Output format for `-p`: `text` (default) or `json` (`{"provider","model","model_ref","text","usage"}`) |
| `--acp` | Run `meh` as an Agent Client Protocol (ACP) server over stdio |
| `-h, --help` / `-V, --version` | Print help or version |

---

## 2. CLI Subcommands

### Providers & Auth
- `meh login chatgpt` — Sign in with ChatGPT via browser OAuth PKCE + loopback callback (creates provider `chatgpt`, stores credentials in OS keyring). Use `/login` in the TUI for all 10 templates.
- `meh login opencode` (aliases `oc`, `opencode_cli`) — Find `opencode` on `PATH` or at `~/.opencode/bin/opencode`, check `opencode --version`, and register an `opencode` provider. No secret is stored: OpenCode manages its own credentials (`opencode auth login`). Pick a model afterwards with `/model`.
- `meh providers [--json]` — Probe enabled providers, compare against the previous session snapshot, and list reachable models (offline providers are reported without failing).
- `meh providers enable <ID>` / `meh providers disable <ID>` — Enable or disable a provider across every config file that defines it.
- `meh providers set <ID> [--display-name <NAME>] [--base-url <URL>] [--default-model <MODEL>]` — Update a provider's display name (non-empty), base URL (`http://` or `https://`), or default model; passing `""` clears `--base-url` or `--default-model`.
- `meh providers remove <ID> --yes` — Remove a provider and any `general.default_provider` / `general.default_model` reference to it (`--yes` required).

#### OpenCode CLI Provider (`open_code_cli`)

Provider kind `open_code_cli` (config aliases `opencode`, `opencode_cli`; label "OpenCode CLI") runs turns through the local OpenCode CLI:

- **Turns**: `opencode run --format json --model <provider/model>[#variant] [--session <id>] [--thinking] [--auto] -- <prompt>`.
- **Models**: discovered via `opencode models`, with a curated fallback list.
- **Effort**: `/effort` `low` / `medium` / `high` / `max` maps to the `#low` / `#medium` / `#high` / `#max` model variant; `high` and `max` also add `--thinking`.
- **Permissions**: `--auto` is passed only under a pure full-access policy (no per-tool overrides). Auto-approve still asks before shell in meh, and OpenCode has no sandbox, so it does not get `--auto`.
- **Sessions**: multi-turn conversations resume with `--session <id>`.
- **Cancel**: `Esc` cancels the running turn and kills the whole process tree.
- **Usage**: `/usage` shows a 7-day OpenCode summary from `opencode stats --days 7 --json` (see [Usage Display](#usage-display)).

### Configuration
All `meh config` keys accept either a dotted key (`keybindings.newline`) or a unique bare field name (`newline`). Secrets are never stored in or exposed via `config.toml` (use `/secrets`).
- `meh config list [--json]` — List all 30 registered settings with their effective values and source layer (`project`, `global`, or `default`).
- `meh config get <KEY>` — Print the effective value of a setting.
- `meh config set <KEY> <VALUE> [--project]` — Validate and write a setting to `~/.meh/config.toml` (or `<cwd>/.meh/config.toml` with `--project`). Booleans accept `true`/`false`, `on`/`off`, `yes`/`no`, `1`/`0`; optional strings clear on `""`, `none`, or `unset`.
- `meh config reset <KEY> [--project]` — Remove a setting override from `~/.meh/config.toml` (or `<cwd>/.meh/config.toml` with `--project`) so the default or other scope takes effect.
- `meh config path` — Show the global and project config file paths and whether each exists.
- `meh config validate` — Validate merged `~/.meh/config.toml` and `<repo>/.meh/config.toml` and report errors/warnings.

```bash
meh config list
meh config set keybindings.newline ctrl+j
meh config set general.startup_usage_check false --project
meh config set general.show_exit_summary false
meh config reset startup_usage_check --project
meh providers set openai --display-name "OpenAI Prod" --default-model gpt-4.1
meh providers disable openai
```

### Usage, Reset Tickets & History
- `meh usage [--provider <ID>]` — Live-probe enabled providers (or one provider), persist statuses/recoveries, and display every enabled provider's status, startup diff, quota windows, and eligible reset tickets (see [Usage Display](#usage-display)). `R` in the view forces a fresh fetch.
- `meh usage --logs [--provider <ID>]` — Show recorded reset event logs from SQLite.
- `meh usage --use-ticket <PROVIDER> --ticket-id <ID> --yes` — Redeem a real provider reset ticket (`--yes` required), log a `ManualTicket` event, and print refreshed usage.
- `meh usage --record-ticket <PROVIDER> --ticket-label <LABEL> [--note <TEXT>]` — Record a ticket already used outside `meh` (does not contact the provider).
- `meh history [--provider <ID>] [--days <N>]` — Print token totals, provider/model breakdowns, and recent sessions (`N >= 1`).

#### Usage Display

`/usage` and `meh usage` both list every enabled provider: live-quota providers first, then API and local ones. Each entry shows:

- **Status badge**: `Ready`, `Rate Limited`, `Auth Expired`, or `Offline`.
- **Plan / source note**, such as `Plan: Plus` or `Plan: Max`.
- **Freshness**, such as `updated 12s ago` or `cached 3m ago · rate-limited, retry in 4m`.
- **Live-quota error**: when the usage endpoint fails, its reason is shown and cached windows stay visible.
- **Local total**: token and cost totals from history.

Each quota window has a wide bar (green below 65%, amber 65–89%, red at 90% or more, using theme colors), a `XX% used (YY% left)` label, and a live countdown with the local clock time, such as `resets in 2h 19m · 14:30` or `6d 2h · Dec 05 20:00`. A countdown past its reset time shows `resetting…`.

- **Claude**: `5h`, weekly, and `Weekly (Opus)` / `Weekly (Sonnet)` when present.
- **Codex**: windows labelled from their real length (`5h`, `7d`, `30d`), plus `Code review · …` limits.
- **OpenCode**: a 7-day summary from `opencode stats --days 7 --json` (sessions, prompts, tokens, cost).
- **Expired Claude login**: shows `Claude OAuth token expired — run 'claude' to refresh login`.

Background refresh is cached: usage endpoints are polled at most every 120 s. On HTTP 429 the interval backs off exponentially (120 s → 240 s → 480 s, capped at 900 s). `R` always forces a fresh fetch.

Keys in the `/usage` view:

| Key | Action |
| --- | --- |
| `R` | Refresh now (forced fetch) |
| `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` | Scroll |
| `Tab` | Switch tab |
| `Esc` | Close |

### Web Search
- `meh search [OPTIONS] <QUERY>...` — Search the web from the command line (see [Web Search](#5-web-search)).
- `meh search auth <tavily|brave|exa|rustxng> [--stdin | --clear]` — Store or remove a search API key/token in the OS credential store.

### Goals, Sessions & Protocols
- `meh goal <OBJECTIVE> --verify <COMMAND>` — Run an autonomous goal loop; completes only when `--verify` succeeds (up to 10 retries, rate-limit pause & auto-resume).
- `meh goal --resume <UUID>` — Resume a saved project goal using its stored verification command.
- `meh sessions [list]` — List live local `meh` sessions discovered via IPC.
- `meh sessions send <ID> <TEXT>...` — Send a message to a running session.
- `meh sessions handoff <ID> --summary <TEXT> [--file <PATH>]...` — Send a structured handoff packet (paths are references only).
- `meh agents [list] [--json]` — List enabled providers usable as subagents with their default models (`--json` for machine output).
- `meh agents run <PROVIDER>[:<MODEL>] <PROMPT>... [--role <ROLE>] [--worktree]` — Run one subagent synchronously (optionally in an isolated git worktree under `.meh/worktrees/`), print output and token usage/cost, and record usage to SQLite history.
- `meh mcp list` — List merged MCP servers from `~/.meh/mcp.json`, `.mcp.json`, and `.meh/mcp.json` with secrets redacted.
- `meh mcp serve [--http [--bind <ADDR>]] [--allow-spawn] [--allow-session-send]` — Serve MCP over stdio (default) or loopback Streamable HTTP (`127.0.0.1:3000`; legacy SSE unsupported). Read-only by default; `--allow-spawn` and `--allow-session-send` opt in to mutations for the server's lifetime.
- `meh connect <SUBCOMMAND>` — Manage MCP tool connectors, apps that use `meh` (T3 Code, Zed, JetBrains, OpenCode, Orca), external ACP agents, and SSH/VPS remotes (see [Connector Hub](#7-connector-hub-connect-meh-connect)).
- `meh update` (alias: `meh upgrade`) `[--check] [--nightly | --version <TAG>] [--from-source] [--with-rustxng] [--prefix <DIR>] [--yes] [--json]` — Check for releases or self-update `meh` over HTTPS with mandatory `SHA256SUMS` verification, `--version` smoke check, and atomic executable replacement.

---

## 3. Interactive TUI Slash Commands

| Command | Aliases | Description |
| --- | --- | --- |
| `/login` | `/add-provider`, `/auth` | Open the 10-template provider onboarding wizard |
| `/providers` | `/p` | Browse providers, status, recovery state, and switch models |
| `/model [<provider>:]<model>` | `/m` | Open the categorized model picker (with API pricing & specs) or switch directly to `provider:model` |
| `/effort [auto\|low\|medium\|high\|max]` | `/thinking` | Inspect or set reasoning/thinking effort (`general.reasoning_effort`); maps to Claude `--effort`, Codex `model_reasoning_effort`, OpenAI `reasoning_effort`, Anthropic `thinking`, ACP `ThoughtLevel`, and OpenCode `#low`/`#medium`/`#high`/`#max` model variants |
| `/usage` | `/u`, `/limits` | View quota windows for every enabled provider (status, freshness, local token/cost totals; `R` refreshes, see [Usage Display](#usage-display)), reset tickets (`[r]` to redeem), and reset logs |
| `/usage record-ticket <provider> <label> [note]` | — | Log an externally used reset ticket locally |
| `/history` | `/stats`, `/tokens` | View token totals, provider/model breakdowns, and past sessions |
| `/theme [<preset>\|set <field> <value>\|reset]` | `/color` | Open the 3-tab theme & style customizer (`Presets` \| `Colors (HSL)` \| `Style & Layout`), apply a preset, set a field, or reset |
| `/goal <objective> --verify <cmd>` | `/g` | Start an autonomous verified goal loop |
| `/goal resume <id>` / `/goal status` | `/g ...` | Resume or list saved project goals |
| `/sessions` | `/sess` | Inspect live `meh` sessions and send messages (warns on same-repo conflict) |
| `/agents [list\|run [--role <role>] [--worktree] <provider>[:<model>] <prompt>\|cancel <id>\|show <id>]` | `/subagents` | Open the live Subagents modal, or list/run/cancel/inspect subagent runs |
| `/shells [list\|run <cmd>\|input <id> <text>\|kill <id>\|show <id>]` | `/sh`, `/bg`, `/tasks` | Open the live Background Shells modal, or list/run/send stdin/kill/inspect background shells |
| `/skills [reload]` | `/sk` | List or reload skills from `~/.agents/`, `~/.meh/`, and `.meh/` |
| `/search [options] <query...>` | `/web`, `/ws` | Search the web in the background and show results in the timeline (see [Web Search](#5-web-search)) |
| `/mcp` | — | List configured MCP servers (secrets redacted) and connected tools |
| `/acp` | — | List configured ACP agents and status |
| `/connect [list\|mcp\|app\|agent\|remote]` | `/conn`, `/integrations` | Open the Connector Hub (`Tools (MCP)`, `Apps`, `Agents (ACP)`, `Remotes (VPS)`) or run a shortcut (see [Connector Hub](#7-connector-hub-connect-meh-connect)) |
| `/permissions [ask\|auto-approve\|full-access]` | `/mode` | Open the interactive Permissions modal (**Standard** 3 modes + **Advanced** per-tool rules; `←`/`→` switch tabs, `Enter` edits a tool rule) or set mode directly |
| `/secrets` | `/secret`, `/vault` | Manage temporary (`once`/`session`) and `persistent` zero-exposure secrets injected into shell commands |
| `/config [list\|get <key>\|set <key> <value>\|reset <key>\|validate]` | `/settings`, `/cfg` | Open the interactive Config modal, or inspect/edit/reset/validate settings with autocomplete (subcommand `set`/`reset` writes to global scope; use `s` in the modal for project scope) |
| `/reload [validate]` | `/reload-config` | Validate and live-reload `config.toml` (global + project); periodic validation & auto-reload configured via `general.config_watch_interval_secs` and `general.auto_reload_config` |
| `/update [check\|apply\|confirm\|nightly\|source\|--with-rustxng\|--yes]` | `/upgrade` | Check for newer releases or self-update `meh` with 2-step confirmation and SHA-256 verification |
| `/compact` | — | Summarize older conversation turns (preserves tool-call/result pairs) |
| `/context` | — | Show loaded instruction docs, skills, prompt size, turns, and MCP tool count |
| `/status` | `/cost`, `/info` | One-shot status card: active `provider:model`, permission mode, effort, CLI tool mode, cwd with git branch and dirty count, session tokens and estimated cost (or plan-covered), MCP servers and skills loaded, and the latest quota summary |
| `/diff` / `/undo` | — | Inspect or revert the latest file checkpoint |
| `/copy [code\|all]` | — | Copy the last assistant reply (default), its last fenced code block (`code`), or the whole transcript (`all`) via OSC 52 plus a native clipboard tool when available (`wl-copy`, `xclip`, `xsel`, `pbcopy`); terminal drag-select still works (no forced mouse capture) |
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
10. **OpenCode CLI** — Local `opencode` CLI (provider kind `open_code_cli`, config aliases `opencode`, `opencode_cli`). No secret is stored; OpenCode manages its own credentials via `opencode auth login`.

`/login` also shows local CLI detection badges (`claude ✓`, `codex ✓`, `opencode ✓`).

---

## 4. TUI Keybindings, Composer & Config Options

### Composer & Running-Agent Controls
- **Submit / Queue**: `Enter` sends your prompt when idle, or queues a follow-up prompt when the agent is busy (auto-dispatched once the current turn finishes).
- **Force-send (Steer)**: `Ctrl+S` (configurable via `[keybindings].steer_send`) interrupts an in-flight turn and immediately sends the composer text.
- **Interrupt / Edit Queue**: `Esc` when busy with queued prompts and an empty composer pulls all queued prompts back into the composer for editing and clears the queue (without interrupting). Otherwise `Esc` interrupts a running agent turn, or when idle closes the active modal, popup, or toast.
- **Quick Permission Cycle**: `Shift+Tab` (when idle on the main screen with no modal, approval, or completion open) cycles permission mode `Ask Me` → `Auto Approve` → `Full Access` → `Ask Me` and persists the selection.
- **Tool Cards Expand/Collapse**: `Ctrl+O` toggles compact (1–3 line summary) vs. expanded view live across all tool cards in the timeline.
- **Timeline Scrolling**: `Alt+↑` / `Alt+↓` scroll the timeline by 3 rows without leaving the composer; `PgUp` / `PgDn` scroll by page.
- **Newline (Multiline Composer)**: `Alt+Enter` by default (configurable via `[keybindings].newline`: `alt+enter`, `shift+enter`, `ctrl+enter`, `ctrl+j`), plus `Shift+Enter`, `Ctrl+J`, trailing `\` + `Enter`, and bracketed paste. The input box auto-expands up to 8 rows.
- **Input History & Readline Shortcuts**: `↑` / `↓` move between lines inside multiline text and browse prior prompts at the top/bottom boundary; `Ctrl+A` / `Ctrl+E` (line start/end), `Ctrl+U` / `Ctrl+K` (kill before/after cursor), `Ctrl+W` (delete word), `Ctrl+L` (clear timeline), `Ctrl+C` (clears input → interrupts busy agent → exits when idle & empty).
- **Consistent 2-Step Modal Navigation**: In tabbed or multi-pane modals (`/config`, `/permissions`, `/providers`, `/theme`), `←` / `→` / `Tab` always navigate between tabs/panes, `↑` / `↓` move inside the focused list, `Enter` enters edit/selection mode and confirms, and `Esc` discards only the current edit or steps back one level.

### Composer Input Shortcuts

| Input | Action |
| --- | --- |
| `!<command>` | **Shell escape**: runs `<command>` inline in the workspace directory and shows its output (exit code, capped and secret-redacted) in the timeline without an LLM turn. Gated by the permission policy for the `shell` tool: **Ask** shows an approval card, **Deny** refuses it. |
| `!&<command>` | Starts `<command>` as a background shell (the previous `!` behavior; see [Background Shells](#6-background-shells--live-subagents)). |
| `@` | Opens fuzzy workspace file completion. Skips `.git`, `target`, `node_modules`, `.meh`, `dist`, `build`, and similar directories, plus secret files (`.env*`, `*.pem`, `*.key`, `id_rsa*`, `credentials.json`). Paths with spaces use quotes: `@"my dir/file.txt"`. |
| `Ctrl+T` | Cycles reasoning effort Auto → Low → Medium → High → Max (persisted like `/effort`). |

- **`@file` attachments**: On submit, referenced files inside the workspace are attached as `<attached_file path="…">` blocks. Only UTF-8 text is attached (32 KiB per file, 96 KiB total); symlink and `..` escapes are rejected. A system line lists the attached and skipped files.
- **Status footer**: Shows `effort:<level>` when effort is not `auto`, `tools:<mode>` when `general.cli_tool_mode` is not `native`, and the current git branch.

### Docked Tool Approval Card
When a tool requires approval, a compact card docks directly above the composer (keeping the timeline visible above) with a structured preview (`$ <command>`, compact diff for `edit_file`/`write_file`, or key-value arguments) and three choices:
1. `Yes, allow once` (default selected)
2. `Yes, allow <tool> for this session` (grants a session-only `Allow` override without writing to `config.toml`)
3. `No, deny`

| Key | Action |
| --- | --- |
| `↑` / `↓`, `←` / `→`, `k` / `j`, `Tab` / `BackTab` | Move selection |
| `Enter` | Confirm selected option |
| `1` / `y` | Allow once |
| `2` / `a` | Allow `<tool>` for this session |
| `3` / `n` / `Esc` | Deny |
| `PgUp` / `PgDn` | Scroll long tool preview |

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
| `general.reasoning_effort` | Enum: `auto`, `low`, `medium`, `high`, `max` | `auto` | Default reasoning / thinking effort level |
| `general.cli_tool_mode` | Enum: `native`, `hybrid`, `meh_only` | `native` | Tool mode for CLI-backed providers (`native` = CLI built-in tools, `hybrid` = CLI native + `meh` MCP, `meh_only` = restrict CLI built-ins & use `meh` MCP) |
| `general.startup_usage_check` | Bool (`true` / `false`) | `true` | Check provider usage at startup |
| `general.live_recovery_polling_secs` | Integer `1..=3600` | `30` | Live recovery polling interval (seconds) |
| `general.config_watch_interval_secs` | Integer `0..=3600` | `15` | Config watch interval in seconds (`0` disables) |
| `general.auto_reload_config` | Bool (`true` / `false`) | `true` | Reload valid configuration changes automatically |
| `general.show_exit_summary` | Bool (`true` / `false`) | `true` | Print a session summary to stdout after quitting the TUI |
| `keybindings.newline` | Enum: `alt+enter`, `shift+enter`, `ctrl+enter`, `ctrl+j` | `alt+enter` | Composer newline binding |
| `keybindings.steer_send` | Enum: `ctrl+s`, `ctrl+enter`, `alt+s`, `shift+enter` | `ctrl+s` | Force-send (steer) binding |
| `skills.load_global_agents_dir` | Bool (`true` / `false`) | `true` | Load global `~/.agents/` directory |
| `skills.load_global_meh_dir` | Bool (`true` / `false`) | `true` | Load global `~/.meh/` skills |
| `skills.load_project_meh_dir` | Bool (`true` / `false`) | `true` | Load project `.meh/` skills |
| `skills.load_compat_files` | Bool (`true` / `false`) | `true` | Load compatibility files (`AGENTS.md`, `CLAUDE.md`, etc.) |
| `sessions.enable_cross_session_ipc` | Bool (`true` / `false`) | `true` | Enable cross-session IPC |
| `sessions.heartbeat_interval_secs` | Integer `1..=300` | `5` | Session heartbeat interval (seconds) |
| `orchestration.max_parallel_subagents` | Integer `1..=64` | `8` | Maximum parallel subagents |
| `orchestration.auto_failover_on_rate_limit` | Bool (`true` / `false`) | `true` | Fail over on rate limit |
| `orchestration.auto_resume_on_reset` | Bool (`true` / `false`) | `true` | Resume on rate-limit reset |
| `web_search.*` | See [Web Search settings](#web-search-settings-web_search) | — | Built-in web search backends and defaults |

### Theme & UI Styling (`/theme` & `update_ui_style`)

- `/theme` — Opens the 3-tab modal (**Presets** | **Colors (HSL)** | **Style & Layout**) using the 2-step browse/edit UX:
  - **Browse mode**: `←` / `→` / `Tab` switch tabs; `↑` / `↓` (`k` / `j`) select a row; `Enter` enters edit mode (or applies the selected preset); `r` resets the selected row to its default (or resets the whole theme on the Presets tab); `Esc` closes the modal and reverts any unsaved live preview.
  - **Edit mode**: `←` / `→` adjust HSL sliders by `±1` (`Shift+←`/`Shift+→` by `±10`) or cycle enum/bool choices with live preview, or type `#RRGGBB` / text; `Enter` confirms and persists to `config.toml`; `Esc` discards the edit and reverts the live preview.
- `/theme <preset>` — Apply a named preset's HSL colors while keeping current style settings and hex overrides. Presets (with short aliases): `sakura-blush` (`sakura`), `rose-quartz` (`rose`), `peach-milk` (`peach`), `midnight-sakura` (`midnight`), `matcha-cream` (`matcha`), `lavender-mist` (`lavender`), `ocean-breeze` (`ocean`), `amber-warm` (`amber`), `monochrome` (`mono`), plus `custom`.
- `/theme set <field> <value>` — Validate and set any `[theme]` field directly (persists to `config.toml`; changing an HSL slider sets `preset` to `custom`).
- `/theme reset` — Reset `[theme]` to `ThemeConfig::default()` (`sakura-blush` and default style settings) and persist.

| Field | Allowed Values / Range | Default | Description |
| --- | --- | --- | --- |
| `preset` | Preset slug/alias (`sakura-blush`, `rose-quartz`, `peach-milk`, `midnight-sakura`, `matcha-cream`, `lavender-mist`, `ocean-breeze`, `amber-warm`, `monochrome`, `custom`) | `sakura-blush` | Named color preset |
| `hue` | Integer `0..=360` | `342` | HSL hue in degrees |
| `saturation` | Integer `0..=100` | `68` | HSL saturation percentage |
| `lightness` | Integer `0..=100` | `78` | HSL lightness percentage |
| `contrast_boost` | Integer `0..=50` (alias `contrast`) | `10` | Contrast boost percentage |
| `appearance` | Enum: `auto`, `dark`, `light` | `auto` | Light/dark mode (`auto` follows terminal `COLORFGBG`) |
| `border_style` | Enum: `rounded`, `plain`, `double`, `thick`, `minimal` (alias `border`) | `rounded` | Panel, composer, and modal border style |
| `density` | Enum: `compact`, `comfortable`, `spacious` | `comfortable` | Vertical spacing between timeline entries |
| `header_style` | Enum: `full`, `minimal`, `hidden` (alias `header`) | `full` | Top bar height (`2` rows, `1` row, or `0` rows) |
| `spinner_style` | Enum: `braille`, `dots`, `sakura`, `cat`, `minimal` (alias `spinner`) | `braille` | Busy activity spinner animation |
| `prompt_symbol` | Text `1..=8` chars (no control chars) | `❯` | Composer prompt prefix |
| `user_label` | Text `1..=24` chars (no control chars) | `You` | Timeline label for user turns |
| `assistant_label` | Text `1..=24` chars (no control chars) | `Meow` | Timeline label for assistant turns |
| `show_footer_hints` | Bool (`true` / `false`) | `true` | Show keybinding hints in the status bar |
| `show_timestamps` | Bool (`true` / `false`) | `false` | Reserved for timeline entry timestamps (stored and validated; not rendered yet) |
| `show_token_bar` | Bool (`true` / `false`) | `true` | Show session token/cost summary in the status bar |
| `accent_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override accent color |
| `surface_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override modal/surface background |
| `text_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override primary text color |
| `muted_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override muted/hint text color |
| `border_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override border color |
| `success_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override success status color |
| `warning_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override warning/approval color |
| `error_hex` | `#RRGGBB` / `RRGGBB`, or `none`/`default`/`""` to clear | `none` | Override error/rate-limit color |

#### Built-in Agent Tool (`update_ui_style`)
Agents can also update the theme and UI style from natural-language requests using the built-in `update_ui_style` tool. It accepts a partial JSON patch containing any `ThemeConfig` field above (plus `"reset": true` to restore defaults first), validates and persists the change to `config.toml`, and updates the live TUI immediately. Its permission key is `update_ui_style` (**Read** access — allowed by default, overridable in `/permissions`).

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
| `web_search.auto_start_rustxng` | Bool (`true` / `false`) | `true` | Automatically start local `rustxng` on demand (with 5 min idle timeout) when targeting a loopback URL |

### RustXNG Prerequisite Setup & Status (`meh search setup` / `meh search status`)

RustXNG ([gitlab.com/sahenjp/rustxng-mirror](https://gitlab.com/sahenjp/rustxng-mirror)) is installed automatically alongside `meh` by `install.sh` and `scripts/install-local.sh` (pass `--skip-rustxng` to opt out). You can also manage it anytime via CLI:

```bash
meh search status                       # check installed rustxng binary, service health, and configured keys
meh search setup                        # download & verify RustXNG into ~/.local/bin/rustxng
meh search setup --force                # reinstall/update RustXNG
meh search setup --from-source          # build RustXNG from gitlab.com/sahenjp/rustxng-mirror via cargo
```

```bash
meh config set web_search.fallback_order tavily,brave
meh config set web_search.rustxng_url http://127.0.0.1:29483
```

### Backend Selection & Fallback

- **`auto`** tries `fallback_order` from first to last, which by default starts with RustXNG. It skips unconfigured backends (Tavily, Brave, and Exa need a key; SearXNG needs a URL; DuckDuckGo needs no key), moves on when a backend returns an error, and reports `provider_used` along with every attempt.
- **An explicit provider** never falls back: if it is unconfigured or fails, the search fails.
- **RustXNG** is the preferred, self-hosted backend: [github.com/sahenjp/RustXNG](https://github.com/sahenjp/RustXNG) (mirror: [gitlab.com/sahenjp/rustxng-mirror](https://gitlab.com/sahenjp/rustxng-mirror)).
- **DuckDuckGo** is a zero-key, best-effort fallback: it reads the HTML results, then tries the Instant Answer API. It never attempts to bypass bot challenges or CAPTCHAs, so it can come back empty; configure RustXNG or an API backend for reliable results.

---

## 6. Background Shells & Live Subagents

### Background Shells (`!&<command>`, `/shells`, `shell`, `manage_shell`)

Background shells run via `sh -c` (Unix) or `cmd /C` (Windows) with piped stdin/stdout/stderr and IDs `sh-1`, `sh-2`, …. Active secrets (from `/secrets` or `request_secret`) are injected identically to foreground `shell`, and all output is scrubbed of secret values before it is stored or shown. Output is kept in a bounded **64 KiB** buffer (oldest output dropped and marked truncated). Killing a shell terminates its entire process group, and all background shells are killed when `meh` exits.

- **Statuses**: `⠋ Running`, `⏳ Waiting` (alive with no output for ≥3s, or a prompt-like trailing line without a newline after ~0.5s idle — e.g. awaiting stdin or an idle server), `✓ Exited(0)`, `✗ Exited(n)`, `⊘ Killed`.
- **Slash shortcuts** (aliases: `/sh`, `/bg`, `/tasks`):
  - `/shells` — Open the 2-pane Background Shells modal (see [TUI Design](./TUI_DESIGN.md#36-shells--background-shells-2-pane-modal)).
  - `/shells list` — List background shells.
  - `/shells run <cmd>` — Launch `<cmd>` in the background.
  - `/shells input <id> <text>` — Send stdin input to a running/waiting shell.
  - `/shells kill <id>` — Terminate a background shell's process group.
  - `/shells show <id>` — Inspect a background shell's status and output.
- **Composer shortcut**: `!&<command>` (e.g., `!&cargo test`) runs `<command>` directly as a background shell without sending a prompt. A plain `!<command>` is a foreground [shell escape](#composer-input-shortcuts) that shows its output inline.
- **Agent tools & permissions**:
  - `shell` accepts optional `background: true`, returning `{id, pid, status, command}` immediately. Background shells follow the `shell` permission rule.
  - `manage_shell` manages background shells with `action: list | status | send_input | kill`, `id`, `input`, and `tail_bytes`. It has its own managed tool key `manage_shell` in `/permissions` → **Advanced** (Shell class: **Ask** under *Ask Me* / *Auto Approve*, **Allow** under *Full Access*). Its read-only `list` and `status` actions never prompt (only an explicit **Deny** blocks them); legacy `plan` mode denies it.

### Live Subagents (`meh agents`, `/agents`, `spawn_subagent`)

Live subagent runs are tracked with IDs `sa-1`, … alongside their role, `provider:model`, status (`⠋ Running`, `✓ Completed`, `✗ Failed`, `⊘ Cancelled`), elapsed time, token usage, estimated cost (recorded to SQLite session history like other usage), output, and optional isolated git worktree under `.meh/worktrees/`. Concurrency is bounded by `orchestration.max_parallel_subagents` (default `8`), and cancellation is cooperative (a cancelled run's late result is discarded).

- **Slash shortcuts** (alias: `/subagents`):
  - `/agents` — Open the 2-pane Live Subagents modal (see [TUI Design](./TUI_DESIGN.md#37-agents--live-subagents-2-pane-modal)).
  - `/agents list` — List live/finished subagent runs.
  - `/agents run [--role <role>] [--worktree] <provider>[:<model>] <prompt>` — Launch a subagent run.
  - `/agents cancel <id>` — Cooperatively cancel a running subagent.
  - `/agents show <id>` — Inspect a subagent run's output and usage.
- **Agent tool & permissions (`spawn_subagent`)**:
  - `spawn_subagent` accepts `action: spawn | list | status | cancel` (default `spawn`), `provider` (`provider_id[:model]`), `model`, `role`, `prompt`, `worktree`, `wait` (block until finished; `timeout_secs` default `600`), and `id`.
  - It has its own managed tool key `spawn_subagent` in `/permissions` → **Advanced** (Shell class: **Ask** under *Ask Me* / *Auto Approve*, **Allow** under *Full Access*). Its read-only `list` and `status` actions never prompt (only an explicit **Deny** blocks them); legacy `plan` mode denies it.

---

## 7. Connector Hub (`/connect`, `meh connect`)

One place for everything `meh` connects to, split by direction:

| Tab | Direction | What it manages |
| --- | --- | --- |
| **Tools (MCP)** | meh → tools | MCP servers `meh` calls (curated catalog + custom) |
| **Apps** | apps → meh | Apps that run `meh`, each through the integration it actually supports |
| **Agents (ACP)** | meh → agents | Other coding agents `meh` drives as providers over ACP |
| **Remotes (VPS)** | meh → hosts | SSH hosts for the `remote_exec` tool |

Apps and how they run `meh`:

| App (`id`) | Runs meh as | Launch | Set up by |
| --- | --- | --- | --- |
| T3 Code (`t3-code`) | ACP agent | `meh --acp` | `meh` writes `providerInstances.meh` in `~/.t3/userdata/settings.json` (`$T3_HOME`) |
| Zed (`zed`) | ACP agent | `meh --acp` | `meh` writes `agent_servers."Meow Harness"` in `~/.config/zed/settings.json` |
| JetBrains IDEs (`jetbrains`) | ACP agent | `meh --acp` | `meh` writes `agent_servers."Meow Harness"` in `~/.jetbrains/acp.json` |
| OpenCode (`opencode`) | MCP server | `meh mcp serve` | `meh` writes `mcp."meow-harness"` in `~/.config/opencode/opencode.json` (`$OPENCODE_CONFIG`) |
| Orca (`orca`) | terminal agent | `meh` | You: Orca → Settings → Agents → Add custom agent (Orca has no settings file to write) |
| Other ACP client (`acp-client`) | ACP agent | `meh --acp` | You: paste the generic `{"command", "args", "env"}` entry |

Writing an app's settings keeps every other key, writes `<file>.bak` first, and refuses files that are not plain JSON (e.g. JSONC with comments). Over ACP, `meh` offers every enabled provider's models grouped by provider (fair share of a 200-entry budget so a large catalog such as OpenRouter cannot hide the others), streams answer/thinking text and tool cards, asks permission on the running tool's card, and honours `session/cancel`.

### TUI Slash Commands (`/connect`)

Aliases: `/conn`, `/integrations`.

- `/connect` — Open the Connector Hub modal (see [TUI Design](./TUI_DESIGN.md#38-connect--connector-hub)).
- `/connect list` — Summarize every tab.
- `/connect mcp [list|add <preset>|remove <name>]` — List MCP connectors, or open the modal with the 2-step confirmation pre-opened to add `<preset>` or remove `<name>` (nothing is written without confirming).
- `/connect app [list|setup <app>|remove <app>|test]` — Show app status; open the confirmation to write or remove `meh` in an app's settings (for Orca / other ACP clients, `setup` posts the manual steps instead); `test` runs a live ACP v1 `initialize` handshake against `meh --acp`.
- `/connect agent [list|add|remove <id>]` — List external ACP agents, open the add form, or open the remove confirmation.
- `/connect remote [list|test <id>|remove <id>]` — List remotes, run a live SSH `BatchMode` connectivity test, or open the 2-step remove confirmation.

### CLI (`meh connect`)

```bash
meh connect list [--json]
meh connect mcp catalog
meh connect mcp add <PRESET> [--project] [--install] [--yes] [--url <URL>] [--root <DIR>]
meh connect mcp add-custom <NAME> (--command <CMD> [--arg <ARG>...] | --url <URL>) [--project]
meh connect mcp remove <NAME> [--project] --yes
meh connect app list [--json]
meh connect app show <APP>
meh connect app setup <APP> [--path <SETTINGS_JSON>] [--yes] [--no-test]
meh connect app remove <APP> [--path <SETTINGS_JSON>] [--yes]
meh connect app test [--in-process]
meh connect agent list [--json]
meh connect agent add <ID> <COMMAND> [ARGS...]
meh connect agent remove <ID> --yes
meh connect remote list [--json]
meh connect remote add <ID> <user@host> [--port <PORT>] [--identity <PATH>] [--working-dir <DIR>] [--mode ask|read-only|allow] [--description <TEXT>]
meh connect remote test <ID>
meh connect remote remove <ID> --yes
```

- `meh connect mcp add`: prints the exact server command before writing; `--install` requires `--yes` in non-interactive use; `--url` applies only to `unity` (HTTP bridge); `--root` overrides the workspace root for `filesystem`.
- `meh connect app setup <APP>` (`APP` is an id from the table above; `t3`, `intellij`, `open-code` are accepted aliases): shows the target file and launch command, asks for confirmation (`--yes` in scripts), writes the entry, and for ACP apps runs the `meh --acp` handshake (`--no-test` skips it). For `orca` and `acp-client` it prints the values to enter by hand.
- `meh connect app show <APP>`: prints the exact settings entry (or manual values) without writing anything.
- `meh connect app test`: spawns `meh --acp` and runs a real ACP v1 `initialize` handshake (15 s timeout); `--in-process` tests the built-in server without spawning a process.
- `meh connect agent add <ID> <COMMAND> [ARGS...]`: registers an external ACP agent as a provider in the global `~/.meh/config.toml` (e.g. `meh connect agent add opencode opencode acp`); pick its models with `/model`.
- `meh connect remote add` writes to the global `~/.meh/config.toml`; passwords and passphrases are never accepted (use SSH keys / `ssh-agent`).

### Curated MCP Connector Catalog

| ID | Launch Command | Runtimes | Secret Env (never stored in `mcp.json`) | Notes |
| --- | --- | --- | --- | --- |
| `blender` | `uvx blender-mcp` | `uvx` (opt: `blender`) | — | Install `blender-mcp` addon in Blender (`127.0.0.1:9876` loopback) |
| `unity` | `uvx --from mcpforunityserver mcp-for-unity` | `uvx` (opt: `unity`, `unityhub`) | — | Install MCP for Unity via UPM; `--url <URL>` selects HTTP bridge |
| `godot` | `npx -y @coding-solo/godot-mcp` | `npx` (opt: `godot`, `godot4`) | — | Requires Node.js (`npx`) and Godot 4 on `PATH` (or `GODOT_PATH`) |
| `playwright` | `npx -y @playwright/mcp@latest` | `npx` | — | Optional install (`--install --yes`): `npx -y playwright install chromium` |
| `figma` | `npx -y figma-developer-mcp --stdio` | `npx` | `FIGMA_API_KEY` | Export in env or store via `/secrets` |
| `github` | `npx -y @modelcontextprotocol/server-github` | `npx` | `GITHUB_PERSONAL_ACCESS_TOKEN` | Export fine-grained PAT in env or store via `/secrets` |
| `context7` | `npx -y @upstash/context7-mcp` | `npx` | — | Optional `CONTEXT7_API_KEY` in env raises rate limits |
| `filesystem` | `npx -y @modelcontextprotocol/server-filesystem <workspace_root>` | `npx` | — | Sandboxed to workspace root (override with `--root <DIR>`) |

### Remote Agent Tools (`remote_list`, `remote_exec`)

- **`remote_list`**: Read-only tool returning configured enabled remotes (`id`, `user@host:port`, `access_mode`, `working_dir`, `description`). Private key paths/contents are never exposed.
- **`remote_exec { remote_id, command, timeout_secs? }`**:
  - **Effective permission**: The stricter of the global `remote_exec` decision (`/permissions` → **Advanced**, Shell class; denied in legacy `plan` mode) and the per-remote `access_mode`:
    - `ask` *(default)* — Always prompts for interactive approval, even under `Full Access`.
    - `read-only` — Still prompts like `ask`, and additionally enforces a conservative **allowlist** guard: only `ls`, `cat`, `df`, `uptime`, `ps`, `grep`, `journalctl`, and `git status`/`git log` with a small set of read-only flags, optionally joined by `|`. Redirections (`>`, `<`), chaining (`;`, `&&`, `||`, `&`), substitution/expansion (`` ` ``, `$(`, `${`, globs), quoting, path-qualified programs (`/bin/rm`), and every other utility (`rm`, `mv`, `cp`, `chmod`, `sudo`, `dd`, `kill`, `systemctl`, package managers, `tee`, `sed -i`, `git push`/`reset`/`checkout`, `find -delete`, …) are rejected before `ssh` runs.
    - `allow` — Follows the global `remote_exec` permission.
  - **Approval preview**: Displays `[REMOTE user@host:port (mode)] $ <command>`.

### Security & Hardening

- **SSH transport**: `ssh` is invoked directly (never via a local shell) with `-o BatchMode=yes`, `-o StrictHostKeyChecking=yes` (weakest permitted when `strict_host_key_checking = false` is `accept-new`; `StrictHostKeyChecking=no` and `UserKnownHostsFile=/dev/null` are never emitted), password/keyboard-interactive auth disabled, agent forwarding and all port forwardings off, `PermitLocalCommand=no`, and `--` option termination before `user@host` (the remote command is passed as a single final argument; `working_dir` is single-quoted).
- **Input & key validation**: `id`, `host`, and `user` reject leading `-`, whitespace, control characters, and shell metacharacters; `port` is `1..=65535`; `connect_timeout_secs` is `1..=60`; `identity_file` must have `chmod 600` (not group/world-readable on Unix).
- **Known hosts**: Hosts must already exist in `~/.ssh/known_hosts` (verify the host fingerprint, then add via `ssh-keyscan` or connect once interactively).
- **Output & secrets**: `remote_exec` output is capped at **64 KiB**, bounded by timeout, and scrubbed through `SecretVault`. `config.toml` and `mcp.json` never store passwords or tokens (`save_server` refuses plaintext secret-looking env values and embedded URL credentials).
- **Project scope clamping**: Remotes defined in project `.meh/config.toml` with `access_mode = "allow"` are clamped to `ask` so a cloned repository cannot grant itself auto-run remote access.

### Remotes Configuration (`[[remotes]]`)

```toml
[[remotes]]
id = "prod"
host = "example.com"
port = 22
user = "deploy"
identity_file = "~/.ssh/id_ed25519"
working_dir = "/srv/app"
access_mode = "ask"               # ask | read_only | allow
strict_host_key_checking = true   # true -> yes; false -> accept-new (never no)
connect_timeout_secs = 10         # 1..=60
enabled = true
description = "Production app host"
```
