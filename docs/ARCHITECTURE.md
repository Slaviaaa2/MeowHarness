# Meow Harness (`meh`) — Technical Architecture

## 1. Crate Dependency Graph

```text
                       +------------+
                       |  meh-cli   |  (clap, binary `meh`, -p, --acp, mcp)
                       +-----+------+
                             |
              +--------------+--------------+
              |                             |
       +------v------+               +------v------+
       |   meh-tui   |               |meh-protocol | (ACP & MCP client/server)
       +------+------+               +------+------+
              |                             |
       +------v-----------------------------v------+
       |             meh-orchestrator              | (tools, /goal, subagents, IPC)
       +------+--------------------+--------+------+
              |                    |        |
       +------v------+      +------v---+    |
       |meh-providers|      |meh-storage|   |
       +------+------+      +------+----+   |
              |                    |        |
              +----------+---------+--------+
                         |
                  +------v------+
                  | meh-config  | (TOML, skills loader, keyring, startup diff)
                  +------+------+
                         |
                  +------v------+
                  |  meh-core   | (pure domain models, zero I/O)
                  +-------------+
```

## 2. Recommended Rust Stack

| Layer | Crate(s) | Rationale |
| --- | --- | --- |
| Async Runtime | `tokio` (`full`) | De-facto standard for concurrent streaming, HTTP, IPC sockets, timers, and subprocesses |
| CLI Parsing | `clap` (`derive`) | Fast, ergonomic subcommands (`meh`, `meh -p`, `meh --acp`, `meh mcp serve`) |
| TUI Engine | `ratatui` + `crossterm` | Lightweight, zero-overhead immediate-mode terminal UI with crisp custom widgets (slider bars, split panes, toast overlays) |
| HTTP / SSE | `reqwest` (`rustls-tls`, `stream`) + `eventsource-stream` | Pure-Rust TLS (no OpenSSL build headaches), SSE streaming for OpenAI/Anthropic/Responses APIs |
| Serialization | `serde`, `serde_json`, `toml` | Typed JSON/SSE payloads and human-editable `.meh/config.toml` |
| Storage | `rusqlite` (`bundled`) | Single-file zero-daemon SQLite database (`~/.meh/history.db`) with bundled SQLite |
| OAuth & Secrets | `oauth2` + `keyring` + AES-GCM local vault fallback | PKCE OAuth2 for "Sign in with ChatGPT"; OS keyring with encrypted fallback on headless Linux |
| ACP | `agent-client-protocol` + `agent-client-protocol-rmcp` | Official Rust SDK for Agent Client Protocol (client, server, proxy) |
| MCP | `rmcp` (`server`, `client`, `macros`, `transport-io`, `transport-streamable-http`) | Official Rust SDK for Model Context Protocol |
| Logging | `tracing` + `tracing-subscriber` + file appender | Structured logs without polluting the TUI stdout/stderr |
| Errors | `thiserror` (libs) + `anyhow` (CLI) | Clean typed errors inside crates, rich context at CLI boundaries |

---

## 3. Data & Persistence Layout (`~/.meh/` & `<project>/.meh/`)

### Global Directory (`~/.meh/`)
```text
~/.meh/
├── config.toml                  # User config, theme HSL settings, provider metadata (no secrets)
├── credentials.enc              # Fallback encrypted credential store (if OS keyring unavailable)
├── history.db                   # SQLite: sessions, messages, token_usage, reset_events, goals
├── runtime/
│   └── last_session_providers.json  # Snapshot of provider statuses at last exit (for recovery diff)
├── sessions/
│   ├── <session-id>.json        # Live session metadata (pid, cwd, active provider, goal, started_at)
│   └── <session-id>.sock        # Unix domain socket for cross-session IPC
├── skills/                      # User global Meow skills (*/SKILL.md)
├── commands/                    # User custom slash commands (*.md)
├── MEOW.md                      # User global instructions
└── logs/
    └── meh.YYYY-MM-DD.log
```

### Project Directory (`<repo>/.meh/`)
```text
<repo>/.meh/
├── MEOW.md                      # Project instructions
├── config.toml                  # Optional project overrides (non-secret)
├── mcp.json                     # Project MCP servers
├── skills/                      # Project skills (*/SKILL.md)
├── commands/                    # Project custom slash commands (*.md)
└── goals/                       # Saved/active /goal state files
```

### Instruction & Skill Discovery Precedence
Loaded and merged at session startup (project overrides global on name collision):
1. `~/.agents/skills/*/SKILL.md` (Global shared `.agents` skills)
2. `~/.claude/skills/*/SKILL.md` (Optional compat)
3. `~/.meh/MEOW.md` & `~/.meh/skills/*/SKILL.md`
4. `<repo>/AGENTS.md` & `<repo>/CLAUDE.md` (if present & enabled)
5. `<repo>/.meh/MEOW.md` & `<repo>/.meh/skills/*/SKILL.md`

---

## 4. SQLite Schema (`meh-storage`)

Core tables to implement in `crates/meh-storage/src/migrations/`:

1. **`sessions`**: `id TEXT PRIMARY KEY`, `started_at INTEGER`, `ended_at INTEGER`, `cwd TEXT`, `default_provider TEXT`, `default_model TEXT`, `title TEXT`
2. **`token_usage_events`**: `id TEXT PRIMARY KEY`, `session_id TEXT`, `provider_id TEXT`, `model_id TEXT`, `input_tokens INTEGER`, `output_tokens INTEGER`, `cache_read_tokens INTEGER`, `cache_write_tokens INTEGER`, `reasoning_tokens INTEGER`, `estimated_cost_usd REAL`, `covered_by_plan INTEGER`, `recorded_at INTEGER`
3. **`reset_events`**: `id TEXT PRIMARY KEY`, `provider_id TEXT`, `kind TEXT` (`manual_ticket` | `scheduled_5h` | `scheduled_1w` | `scheduled_1m` | `special_detected`), `window_type TEXT`, `previous_status TEXT`, `new_status TEXT`, `note TEXT`, `occurred_at INTEGER`
4. **`goals`**: `id TEXT PRIMARY KEY`, `session_id TEXT`, `title TEXT`, `spec_json TEXT`, `status TEXT`, `updated_at INTEGER`
5. **`provider_status_snapshots`**: `provider_id TEXT PRIMARY KEY`, `status_json TEXT`, `captured_at INTEGER`

---

## 5. Security & Credential Handling

- **Never store API keys, OAuth refresh tokens, or session tokens in `config.toml` or SQLite.**
- `CredentialStore` interface (`meh-config::credentials`):
  - Primary: OS Keyring (`service = "meow-harness"`, `account = "<provider_id>"`).
  - Fallback (headless Linux / D-Bus absent): Argon2id + AES-256-GCM encrypted file at `~/.meh/credentials.enc` with `0600` permissions.
- Redact `sk-...`, `Bearer ...`, `x-api-key`, and OAuth tokens in all `tracing` layers and error displays.
