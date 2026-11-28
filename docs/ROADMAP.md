# Implementation Roadmap & Status

All planned core phases (`T00`–`T12`) are implemented and verified under `cargo test --workspace`.

| Phase | Scope | Tickets | Status |
| --- | --- | --- | --- |
| **Phase 0** | Repo structure, specs, `.meh/`, workspace skeleton | `T00` | Done |
| **Phase 1** | Config merge, `.agents`/`.meh` skill loader, `CredentialStore`, SQLite storage & history | [`T01`](./tasks/T01.md), [`T02`](./tasks/T02.md) | Done |
| **Phase 2** | OpenAI/Anthropic/Grok/Gemini compat, Claude/Codex/Custom CLI, ChatGPT OAuth, `UsageService`, T3-style reset tickets (`cedar_ember` / `wham`), `ResetDetector` | [`T03`](./tasks/T03.md), [`T04`](./tasks/T04.md), [`T05`](./tasks/T05.md) | Done |
| **Phase 3** | Sakura Blush TUI, `/theme` HSL sliders, `/login` (9 templates), `/providers`, `/usage`, `/history`, startup banner, live recovery toast, all built-in slash commands | [`T06`](./tasks/T06.md), [`T07`](./tasks/T07.md), [`T08`](./tasks/T08.md) | Done |
| **Phase 4** | Tool loop, checkpoints (`/diff`, `/undo`), `/goal` failover/resume, cross-provider subagents, cross-session IPC | [`T09`](./tasks/T09.md), [`T10`](./tasks/T10.md) | Done |
| **Phase 5** | MCP client/server (`rmcp`, stdio & Streamable HTTP) & ACP client/server (`agent-client-protocol`) | [`T11`](./tasks/T11.md), [`T12`](./tasks/T12.md) | Done |
| **Release** | `install.sh` one-command installer/updater, CI & multi-target Release workflows | — | Done |

---

## Remaining Follow-Ups (Post-v0.1.0)

- Session conversation resume CLI flags (`meh --resume <SESSION_ID>`, `meh --continue`) and `meh mcp add` / `test`.
- TUI encrypted-vault passphrase prompt fallback when no OS keyring is available.
- Live verification of unofficial Claude (`cedar_ember`) and ChatGPT (`wham`) reset-ticket endpoints against real accounts, plus macOS Keychain support for Claude CLI usage.
- Cross-platform testing on native Windows (named-pipe IPC) and macOS (long socket paths).
