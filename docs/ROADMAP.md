# Meow Harness (`meh`) — Implementation Roadmap & Task Matrix

This roadmap organizes the implementation into parallelizable phases. Each ticket under [`docs/tasks/`](./tasks/) defines exact crate ownership, dependencies, and acceptance criteria so multiple coding agents can work concurrently without conflicts.

---

## Phase Overview

| Phase | Goal | Tickets | Parallelizable? |
| --- | --- | --- | --- |
| **Phase 0 (Done)** | Repo structure, specs, `.meh/`, compiling Rust workspace skeleton | `T00` (Scaffolded) | — |
| **Phase 1: Core Config, Storage & Secrets** | Config TOML, `.agents`/`.meh` skill loader, keyring/AES credential vault, SQLite schema & history store | `T01`, `T02` | Yes (`T01` & `T02` independent) |
| **Phase 2: Provider Adapters & Usage/Reset Engine** | OpenAI-compat, Anthropic-compat, Claude CLI/SDK, Sign in with ChatGPT OAuth, Codex/Grok/CLI adapters, Usage polling, Reset Tickets, Startup diff & Live `ResetDetector` | `T03`, `T04`, `T05` | Yes (`T03`, `T04`, `T05` parallel once `T01`/`T02` ready) |
| **Phase 3: Sakura TUI & Core Commands** | Claude Code-style TUI shell, Sakura Pink theme + `/theme` sliders, `/login`, `/providers`, `/usage`, `/history`, startup banner & live recovery toast | `T06`, `T07`, `T08` | Mostly parallel (`T07` & `T08` split by modal/view) |
| **Phase 4: Harness Tools, `/goal`, Subagents & Cross-Session IPC** | File/Shell tool loop + permissions, `/goal` autonomous loop + failover, cross-provider subagents, `~/.meh/sessions/*.sock` IPC | `T09`, `T10` | Yes |
| **Phase 5: ACP & MCP Ecosystem** | `rmcp` client/server (`meh mcp serve`) + `agent-client-protocol` client/server (`meh --acp`) | `T11`, `T12` | Yes |

---

## Dependency Graph

```text
T01 (Config, Skills, CredentialStore) ──+──> T03 (OpenAI & Anthropic Compat Adapters)
                                        ├──> T04 (Claude CLI/SDK, ChatGPT OAuth, Codex/Grok/CLI)
T02 (SQLite Storage & Stats/ResetLog) ──+──> T05 (UsageTracker, Reset Tickets & ResetDetector)
                                        │
        ┌───────────────────────────────┴───────────────────────────────┐
        v                               v                               v
T06 (TUI Shell & /theme Sliders)   T07 (/providers, /login, Startup)  T08 (/usage & /history Views)
        │                               │                               │
        └───────────────────────────────┬───────────────────────────────┘
                                        v
                   T09 (Tool Engine, Permissions & /goal)  ||  T10 (Subagents & Cross-Session IPC)
                                        │                               │
                                        v                               v
                   T11 (MCP Client & Server via rmcp)      ||  T12 (ACP Client & Server)
```
