# Technical Architecture

## 1. Crate Dependency Graph

```text
                       +------------+
                       |  meh-cli   |  (clap, binary `meh`, TUI host, -p, --acp, mcp)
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
                  | meh-config  | (TOML, skills loader, CredentialStore, startup diff)
                  +------+------+
                         |
                  +------v------+
                  |  meh-core   | (pure domain models, zero I/O)
                  +-------------+
```

---

## 2. Runtime Stack

| Layer | Crates | Role |
| --- | --- | --- |
| CLI | `clap` (`derive`), `anyhow` | Argument parsing, subcommands, top-level error reporting |
| TUI | `ratatui`, `crossterm`, `unicode-segmentation` | Sakura Blush terminal UI, modals, theme sliders, toasts |
| Async & HTTP | `tokio`, `reqwest` (`rustls-tls`) | Pure-Rust TLS HTTP/SSE clients, OAuth PKCE, ACP/MCP transports |
| Storage | `rusqlite` (`bundled`), `serde`, `serde_json`, `toml` | Single-file SQLite (`history.db`) + TOML/JSON config & snapshots |
| Auth & Crypto | `keyring`, `argon2`, `aes-gcm`, `jsonwebtoken`, `sha2`, `zeroize` | OS keyring, encrypted local vault, OIDC JWT verification |
| Protocols | `agent-client-protocol`, `rmcp` | Native ACP v1 & MCP (stdio / Streamable HTTP) |

---

## 3. Filesystem Layout

### Global (`~/.meh/`)
```text
~/.meh/
├── config.toml                       # Settings, theme HSL, provider metadata (no secrets)
├── credentials.enc                   # Encrypted vault fallback (0600, Argon2id + AES-256-GCM)
├── history.db                        # SQLite: sessions, tokens, reset_events, goals, statuses
├── mcp.json                          # Global MCP server definitions
├── runtime/last_session_providers.json  # Provider snapshot for startup recovery diff
├── sessions/<id>.{json,sock}         # Cross-session IPC beacons & Unix sockets
├── MEOW.md                           # Global instructions
├── skills/<name>/SKILL.md            # Global skills
└── commands/<name>.md                # Global custom commands
```

### Project (`<repo>/.meh/`)
```text
<repo>/.meh/
├── MEOW.md                           # Project instructions
├── config.toml                       # Optional non-secret overrides
├── mcp.json                          # Project MCP servers (also reads <repo>/.mcp.json)
├── skills/<name>/SKILL.md            # Project skills (overrides global on collision)
├── commands/<name>.md                # Project custom commands
├── goals/<id>.json                   # Saved /goal state & lockfiles
└── worktrees/<agent-id>/             # Isolated git worktrees created by subagents
```

### Instruction & Skill Precedence (lowest → highest)
1. `~/.agents/skills/*/SKILL.md`
2. `~/.claude/skills/*/SKILL.md`
3. `~/.meh/MEOW.md` & `~/.meh/skills/*/SKILL.md`
4. `<repo>/AGENTS.md` & `<repo>/CLAUDE.md`
5. `<repo>/.meh/MEOW.md` & `<repo>/.meh/skills/*/SKILL.md`

---

## 4. SQLite Schema (`crates/meh-storage`)

- **`sessions`**: `id`, `started_at`, `ended_at`, `cwd`, `default_provider`, `default_model`, `title`
- **`token_usage_events`**: `id`, `session_id`, `provider_id`, `model_id`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens`, `estimated_cost_usd`, `covered_by_plan`, `recorded_at`
- **`reset_events`**: `id`, `provider_id`, `kind` (`manual_ticket` | `scheduled_5h` | `scheduled_1w` | `scheduled_1m` | `special_detected`), `window_type`, `note`, `occurred_at`
- **`goals`**: `id`, `spec_json`, `status`, `updated_at`
- **`provider_status_snapshots`**: `provider_id`, `status_json`, `captured_at`

---

## 5. Security Invariants

- Secrets (API keys, OAuth tokens, MCP auth headers) never touch `config.toml`, SQLite, `Debug` output, or CLI listings.
- `CredentialStore` defaults to the OS keyring (`service = "meow-harness"`) and provides `EncryptedFileCredentialStore` (`Argon2id` + `AES-256-GCM`, `0600`).
- External MCP tools are treated as potentially mutating regardless of server-reported read-only hints.
- Built-in file tools enforce workspace root boundaries (including symlink checks); shell commands and external agents are not OS-sandboxed.
