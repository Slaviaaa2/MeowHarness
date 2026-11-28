# Product Specification

**Meow Harness (`meh`)** is a lightweight, Rust-based AI coding & agent harness CLI that unifies cloud APIs, subscription CLIs, local servers, and ACP/MCP agents under a single **Sakura Blush (薄ピンク)** terminal interface.

## Core Design Goals

1. **Multi-provider freedom without friction**: OpenAI-compatible, Anthropic-compatible, Claude CLI, Sign in with ChatGPT (OAuth PKCE + OIDC), Codex CLI, Grok, Gemini, ACP agents, and custom non-interactive CLIs all register via `/login` and share one adapter interface.
2. **Quota transparency & reset awareness**: Track rate-limit windows, redeem supported reset tickets (Claude `cedar_ember`, Codex/ChatGPT `wham`), record external tickets locally, highlight providers that recovered since the previous session, and alert live on unexpected mid-session recovery.
3. **Calm, customizable TUI**: Minimal-chrome interactive shell with a soft-pink default palette, interactive HSL `/theme` sliders, `@file`/`/command` completion, inline permission prompts, and `/diff`/`/undo` checkpoints.
4. **Full agentic ecosystem**: Local file/search/shell tools with 4 permission modes, `.agents` + `.meh` skills/instructions, verified `/goal` autonomous loops, cross-provider subagents, cross-session IPC, and native ACP + MCP client/server support.

For detailed references, see:
- [CLI & Slash Commands](./COMMANDS.md)
- [Providers & Reset Recovery](./PROVIDERS.md)
- [TUI Design & Theme](./TUI_DESIGN.md)
- [Orchestration, Skills, IPC, ACP & MCP](./ORCHESTRATION_AND_PROTOCOLS.md)
- [Architecture & Security](./ARCHITECTURE.md)
- [Roadmap & Status](./ROADMAP.md)
