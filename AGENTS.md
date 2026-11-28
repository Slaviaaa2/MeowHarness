# AGENTS.md — Instructions for Coding Agents Working on Meow Harness (`meh`)

Welcome! This repository is structured so that multiple coding agents (Claude, Codex, Gemini, Meow Harness itself, etc.) can immediately understand the architecture, pick up an isolated task ticket, and implement production-quality Rust code without stepping on each other's toes.

---

## 1. Repository Map

| Path | Purpose |
| --- | --- |
| `crates/meh-core` | Pure domain models (`ProviderKind`, `UsageSnapshot`, `ResetEvent`, `ThemeConfig`, `GoalState`, `SessionStats`, errors). **No I/O, no network, no TUI.** |
| `crates/meh-config` | TOML/JSON config (`~/.meh/`, `<project>/.meh/`), `.agents/` & `.meh/` skill/markdown discovery, credential store trait, previous-session rate-limit snapshot diffing. |
| `crates/meh-storage` | SQLite persistence layer & schema migrations (token history, sessions, reset event logs, goal state). |
| `crates/meh-providers` | `ProviderAdapter` & `UsageTracker` traits, adapters (OpenAI-compat, Anthropic-compat, Claude CLI/SDK, ChatGPT OAuth, Codex CLI, Grok, ACP, Generic CLI), mid-session reset detector. |
| `crates/meh-orchestrator` | Tool execution engine, cross-provider subagent supervisor, `/goal` autonomous loop, cross-session IPC (`~/.meh/sessions/*.sock`). |
| `crates/meh-protocol` | ACP (`agent-client-protocol`) client/server & MCP (`rmcp`) client/server bridges. |
| `crates/meh-tui` | `ratatui` + `crossterm` TUI, Sakura Pink default palette, `/theme` slider-bar UI, `/providers`, `/usage`, `/history`, `/login`, startup recovery banner, live toast notifications. |
| `crates/meh-cli` | Binary crate producing `meh`. `clap` CLI parser, `--print` (`-p`) headless mode, `--acp` mode, `mcp` subcommand, TUI launcher. |
| `docs/` | Complete product, architecture, provider, TUI, command, protocol specs, and task tickets (`docs/tasks/T01.md` – `T12.md`). |
| `.meh/` | Project-local Meow Harness config, `MEOW.md`, and repo-specific `skills/`. |

---

## 2. Build, Check, and Test Commands

Run these from the repository root (`/mnt/hdd/Developments/MeowHarness`):

```bash
# Fast typecheck across all crates
cargo check --workspace

# Run unit & integration tests
cargo test --workspace

# Lint & formatting checks (maintain clean warnings-free builds)
cargo clippy --workspace --all-targets
cargo fmt --all -- --check

# Run the CLI binary
cargo run -p meh-cli -- --help
cargo run -p meh-cli -- providers
```

**Hard Rule:** Do not declare a task complete unless `cargo check --workspace` and `cargo test --workspace` pass after your final edit.

---

## 3. Architectural Invariants (Read Before Editing)

1. **Dependency Direction (No Cycles)**:
   - `meh-core` depends only on `serde`, `thiserror`, `uuid` (pure types & helpers).
   - `meh-config` and `meh-storage` depend on `meh-core`.
   - `meh-providers` depends on `meh-core` and `meh-config`.
   - `meh-protocol` depends on `meh-core` and `meh-config`.
   - `meh-orchestrator` depends on `meh-core`, `meh-config`, `meh-storage`, `meh-providers`, `meh-protocol`.
   - `meh-tui` depends on `meh-core`, `meh-config`, `meh-storage`, `meh-providers`, `meh-orchestrator`.
   - `meh-cli` wires everything together.
2. **UI Theme Must Never Hardcode Colors**:
   - All TUI widgets must read colors from `ThemePalette` (generated from `ThemeConfig`, defaulting to Sakura Light Pink). Never hardcode `Color::Cyan` or `Color::Magenta` inside widgets.
3. **Secrets Never Touch Logs or Plain Config**:
   - API keys, OAuth access/refresh tokens, and session cookies must go through `CredentialStore` (OS keyring with encrypted local fallback), never `config.toml` or `tracing` logs.
4. **Every Reset Event Must Be Logged**:
   - Any manual ticket reset, scheduled window expiration (`5h`, `1w`, `1m`), or mid-session unexpected recovery **must** emit a structured `ResetEvent` persisted to `meh-storage` and surfaced in `/usage`.
5. **Startup & Mid-Session Recovery UX**:
   - Startup always compares `prev_session_snapshot` against live/cached status so previously rate-limited providers that are now available are explicitly marked `RecoveredSinceLastSession`.
   - Live mid-session recovery emits a `RecoveryNotification` event to the TUI/CLI event bus.
6. **Lightweight & Cross-Platform**:
   - Prefer pure-Rust or minimal-dependency crates (`rusqlite` with `bundled`, `rustls` over OpenSSL, `ratatui` + `crossterm`). Avoid heavy runtimes (no Electron, no Python runtime requirement for core `meh`).

---

## 4. How to Pick Up Work

1. Check [`docs/ROADMAP.md`](./docs/ROADMAP.md) to see phase ordering and dependencies.
2. Open an unclaimed ticket in [`docs/tasks/`](./docs/tasks/) (e.g., `T01`–`T12`).
3. Follow relevant skills in [`.meh/skills/`](./.meh/skills/) (e.g., `implement-provider`, `implement-slash-command`).
4. Keep edits scoped to the crate(s) listed in your ticket. Add unit tests for all new logic and state transitions.
5. Update documentation if you add new CLI flags, slash commands, or config keys.
