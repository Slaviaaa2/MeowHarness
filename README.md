# Meow Harness (`meh`)

A lightweight, Rust-based AI coding & agent harness CLI with a **Sakura Blush (薄ピンク)** TUI, multi-provider routing, usage/reset-ticket tracking, autonomous `/goal` loops, cross-session IPC, and native **ACP** / **MCP** support.

---

## Install & Update

```bash
# Latest stable release (also updates an existing install)
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/MeowHarness/main/install.sh | bash

# Rolling nightly build from main
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/MeowHarness/main/install.sh | bash -s -- --nightly

# Built-in self-update (CLI: `meh update` / `meh upgrade`, TUI: `/update` / `/upgrade`)
meh update --check
meh update                    # latest stable release (SHA-256 verified)
meh upgrade --nightly --yes   # rolling nightly build from main
```

Options via `bash -s --`:

| Option | Effect |
| --- | --- |
| `--nightly` | Install or update to the rolling `nightly` build from `main` |
| `--version vX.Y.Z` | Install a specific release tag (default: `latest`) |
| `--prefix DIR` | Install directory (default: `~/.local/bin`, or `MEH_INSTALL_DIR`) |
| `--from-source` | Build from Git via `cargo install --locked` |
| `--skip-rustxng` | Skip installing the standard prerequisite `rustxng` search engine |
| `--update-rustxng` | Force reinstall/update of `rustxng` even if already present |
| `--uninstall` | Remove the installed `meh` binary |

Both `install.sh` and `./scripts/install-local.sh` automatically install **[RustXNG](https://gitlab.com/sahenjp/rustxng-mirror)** alongside `meh` as the standard default search backend (verified via SHA-256; auto-started on demand with an idle timeout when `web_search` runs). You can also run `meh search setup` or `meh search status` anytime.

Build & deploy directly from a local checkout:

```bash
./scripts/install-local.sh            # release build -> ~/.local/bin/meh (+ rustxng)
./scripts/install-local.sh --pull     # git pull --ff-only, then build & deploy
./scripts/install-local.sh --symlink  # symlink ~/.local/bin/meh -> target/release/meh
```

Or install with Cargo:

```bash
cargo install --git https://github.com/Slaviaaa2/MeowHarness.git --locked meh-cli
```

---

## Quick Start

```bash
# Launch the interactive TUI (Sakura Blush theme by default)
meh

# Sign in with ChatGPT OAuth (or use /login inside the TUI for all 9 provider templates)
meh login chatgpt

# Run a single non-interactive prompt (supports `provider:model` syntax)
meh -p --model openai:gpt-4.1 "Summarize src/main.rs"
meh -p --output-format json "List TODOs in this repo"

# Inspect live provider health, quotas, and reset logs
meh providers
meh usage
meh usage --logs

# Inspect or update configuration & providers
meh config list
meh config set keybindings.newline ctrl+j
meh config set general.startup_usage_check false --project
meh providers disable <id>

# Search the web (store an API key first, or run a local RustXNG)
meh search auth tavily
meh search "rust async runtime" -n 3

# Run an autonomous goal loop with verification
meh goal "Fix failing unit tests" --verify "cargo test --workspace"

# Run a synchronous subagent from the CLI (or use !cmd, /shells, /agents inside the TUI)
meh agents list
meh agents run codex:gpt-5 "review the diff"
# Inside the TUI: !cargo test | /shells | /agents run codex:gpt-5 "review the diff"

# Serve as an ACP agent or MCP server
meh --acp
meh mcp serve
```

---

## Key Features

- **9 Provider Templates (`/login`)**: OpenAI-compatible, Anthropic-compatible, Claude CLI, ChatGPT OAuth (PKCE + OIDC), Codex CLI, Grok (xAI), Gemini, external ACP agents, and Custom CLI. Secrets stay in the OS keyring (`CredentialStore`), never in `config.toml`.
- **Quotas, Reset Tickets & Recovery Alerts (`/usage`, `/providers`)**:
  - Live quota windows & banked reset ticket redemption for Claude (`cedar_ember`) and Codex/ChatGPT (`wham`), plus HTTP rate-limit header tracking (`x-ratelimit-*`, `anthropic-ratelimit-*`).
  - Startup diff highlights providers that recovered since the previous session (`RecoveredSinceLastSession`), and mid-session monitoring pops live toast alerts on unexpected resets (`SpecialDetected`).
  - Every manual, scheduled, and detected reset is logged to SQLite (`~/.meh/history.db`).
- **Sakura Blush TUI & Interactive Modals**:
  - Clean frameless timeline with distinct user accent rails (`▎`), framed code blocks, compact collapsible tool cards (`Ctrl+O` to expand/collapse), `Shift+Tab` quick permission-mode cycling, and a docked one-handed tool approval card (`↑`/`↓` + `Enter`, `1`/`2`/`3`, `y`/`a`/`n`, `Esc`, including session-only allow).
  - 3-tab `/theme` customizer (`Presets` | `Colors (HSL)` | `Style & Layout` with 9 presets, appearance, borders, density, spinners, and `#RRGGBB` overrides) plus natural-language live styling via the built-in `update_ui_style` agent tool; see [`docs/TUI_DESIGN.md`](./docs/TUI_DESIGN.md) and [`docs/COMMANDS.md`](./docs/COMMANDS.md).
  - Post-`/quit` session summary printed on exit (duration, turns, token breakdown, cost/plan-covered, per-model breakdown; toggleable via `general.show_exit_summary`).
  - Multiline auto-expanding composer (`Alt+Enter` / `Shift+Enter` / `Ctrl+Enter` / `Ctrl+J` configurable via `[keybindings].newline`, trailing `\`, bracketed paste), input history (`↑`/`↓`), Readline shortcuts (`Ctrl+A/E/U/K/W/L`), `Esc` turn interruption or queued-prompt editing (`↳ Queued`), `Alt+↑`/`Alt+↓` scroll, and `Ctrl+S` force-send steering (`[keybindings].steer_send`).
  - Consistent 2-step modal navigation & editing (`←`/`→`/`Tab` stay at tab/pane level, `Enter` enters edit mode & confirms, `Esc` discards/steps back) across `/config`, `/permissions`, `/providers`, `/model`, `/usage`, `/theme`, and `/secrets`.
  - In-app `/config` (`/settings`, `/cfg`) modal & `meh config` CLI for all 27 typed settings (Global & Project scopes), plus live `/providers` management (`e` edit, `t` toggle, `d` delete, `a` add) and `meh providers enable|disable|set|remove` — all syncing immediately without losing conversation history.
  - Live `/reload [validate]` and `meh config validate`, plus periodic background config validation & safe auto-reload (`config_watch_interval_secs`, `auto_reload_config`).
  - Categorized `/model` picker grouped by provider with API input/output/cache pricing, context window, and capability details.
- **Built-in Web Search (`meh search`, `/search`, `web_search` tool)**: [RustXNG](https://github.com/sahenjp/RustXNG) ([mirror](https://gitlab.com/sahenjp/rustxng-mirror)) first, with automatic fallback to Tavily, Brave, Exa, SearXNG, and a zero-key best-effort DuckDuckGo backend. API keys stay in the OS keyring or environment variables. See [Web Search](./docs/COMMANDS.md#5-web-search).
- **Agentic Harness & Security**:
  - Built-in file/search/shell tools with 3 standard permission modes (**Ask Me**, **Auto Approve**, **Full Access**) plus per-tool overrides in `/permissions` (**Standard** & **Advanced** tabs).
  - Zero-exposure secret vault (`/secrets` & `request_secret` tool): enter temporary (`once` / `session`) or `persistent` credentials (e.g., `sudo` passwords, tokens) in a masked prompt without ever revealing values to the LLM; secrets are injected only into shell child processes (`MEH_SECRET_*` or `0600` temp file `MEH_SECRET_FILE_*`) and automatically redacted from stdout/stderr.
  - Autonomous `/goal` loop with verification retries, rate-limit failover, and auto-resume.
  - **Background Shells (`!cmd`, `/shells`, `shell(background)`, `manage_shell`)**: Run non-blocking shell commands with secret injection/scrubbing, 64 KiB bounded output logs, idle/waiting detection, stdin input, and process-group kill.
  - **Live Subagents (`meh agents`, `/agents`, `spawn_subagent`)**: Spawn concurrent cross-provider subagents (with optional `.meh/worktrees/` git worktrees), inspect live output/tokens/cost, cancel cooperatively, or insert results into the conversation.
  - Cross-session IPC (`/sessions`), and `.agents` / `.meh` skills & instructions (`MEOW.md`, `AGENTS.md`, `CLAUDE.md`).
  - Native **ACP** client & server (`meh --acp`) and **MCP** client & server (`meh mcp serve` over stdio or loopback Streamable HTTP).
- **Connector Hub (`/connect`, `meh connect`)**: One hub, split by direction (see [`docs/COMMANDS.md`](./docs/COMMANDS.md#7-connector-hub-connect-meh-connect)):
  - **Tools (MCP)**: Curated catalog (`blender`, `unity`, `godot`, `playwright`, `figma`, `github`, `context7`, `filesystem`) plus custom stdio/HTTP servers with runtime detection, 2-step confirmation, and zero-secret `mcp.json` persistence.
  - **Apps**: Use `meh` from T3 Code, Zed and JetBrains IDEs (ACP agent, `meh --acp` — every enabled provider's models show up grouped by provider), OpenCode (MCP server, `meh mcp serve`), and Orca (terminal agent, manual steps). Settings are merged with a `.bak` backup.
  - **Agents (ACP)**: External ACP agents (e.g. `opencode acp`) that `meh` drives as providers.
  - **Remotes (VPS / SSH)**: Hardened SSH remote registry (`BatchMode=yes`, `StrictHostKeyChecking=yes`, `Ask`/`ReadOnly`/`Allow` guardrails, and `SecretVault` redaction) exposed to agents via `remote_list` and `remote_exec`.
  ```bash
  meh connect mcp add playwright
  meh connect app setup t3-code
  meh connect remote add prod deploy@example.com --mode read-only
  ```

---

## Documentation

| Document | Contents |
| --- | --- |
| [`docs/COMMANDS.md`](./docs/COMMANDS.md) | CLI flags, subcommands, and interactive `/slash` commands |
| [`docs/PROVIDERS.md`](./docs/PROVIDERS.md) | Provider adapters, OAuth, usage/reset tickets, and recovery detection |
| [`docs/TUI_DESIGN.md`](./docs/TUI_DESIGN.md) | Sakura Blush palette, layout, and modal specifications |
| [`docs/ORCHESTRATION_AND_PROTOCOLS.md`](./docs/ORCHESTRATION_AND_PROTOCOLS.md) | Skills, `/goal`, subagents, cross-session IPC, ACP & MCP |
| [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md) | Crate graph, runtime stack, `~/.meh/` layout, SQLite schema, security |
| [`docs/SPEC.md`](./docs/SPEC.md) | High-level product goals and scope |
| [`docs/ROADMAP.md`](./docs/ROADMAP.md) | Phase status (`T01`–`T12`) and known follow-ups |

---

## Development

See [`AGENTS.md`](./AGENTS.md) for workspace invariants and coding conventions.

```bash
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```
