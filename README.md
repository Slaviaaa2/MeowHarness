# Meow Harness (`meh`)

A lightweight, Rust-based AI coding & agent harness CLI with a **Sakura Blush (薄ピンク)** TUI, multi-provider routing, usage/reset-ticket tracking, autonomous `/goal` loops, cross-session IPC, and native **ACP** / **MCP** support.

---

## Install & Update

```bash
# Latest stable release (also updates an existing install)
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/MeowHarness/main/install.sh | bash

# Rolling nightly build from main
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/MeowHarness/main/install.sh | bash -s -- --nightly
```

Options via `bash -s --`:

| Option | Effect |
| --- | --- |
| `--nightly` | Install or update to the rolling `nightly` build from `main` |
| `--version vX.Y.Z` | Install a specific release tag (default: `latest`) |
| `--prefix DIR` | Install directory (default: `~/.local/bin`, or `MEH_INSTALL_DIR`) |
| `--from-source` | Build from Git via `cargo install --locked` |
| `--uninstall` | Remove the installed `meh` binary |

Build & deploy directly from a local checkout:

```bash
./scripts/install-local.sh            # release build -> ~/.local/bin/meh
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

# Run a single non-interactive prompt
meh -p --provider openai --model gpt-4.1 "Summarize src/main.rs"
meh -p --output-format json "List TODOs in this repo"

# Inspect live provider health, quotas, and reset logs
meh providers
meh usage
meh usage --logs

# Run an autonomous goal loop with verification
meh goal "Fix failing unit tests" --verify "cargo test --workspace"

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
- **Sakura Blush TUI & `/theme` Sliders**: Scrollable timeline, inline tool approval cards, `@file` & `/command` fuzzy autocomplete, `/diff` / `/undo` checkpoints, and live HSL slider theme customizer.
- **Agentic Harness**:
  - Built-in file/search/shell tools with permission modes (`ask`, `auto-edit`, `plan`, `full-auto`).
  - Autonomous `/goal` loop with verification retries, rate-limit failover, and auto-resume.
  - Cross-provider subagents (`/agents run <provider>[:<model>] <prompt>`), cross-session IPC (`/sessions`), and `.agents` / `.meh` skills & instructions (`MEOW.md`, `AGENTS.md`, `CLAUDE.md`).
  - Native **ACP** client & server (`meh --acp`) and **MCP** client & server (`meh mcp serve` over stdio or loopback Streamable HTTP).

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
