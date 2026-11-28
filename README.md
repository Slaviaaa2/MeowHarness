# Meow Harness (`meh`)

**Meow Harness (`meh`)** is a lightweight, modern, Rust-first AI coding & agent harness CLI inspired by the ergonomics of Claude Code CLI — designed to unify **OpenAI/Anthropic API-compatible endpoints**, **Claude (`claude -p` / Agents SDK)**, **ChatGPT ("Sign in with ChatGPT" OAuth)**, **Codex CLI**, **Grok / xAI**, **non-interactive CLI agents**, and **ACP / MCP agents** under a single fast terminal interface.

> Default aesthetic: **Sakura Blush (薄ピンク)** — with an interactive `/theme` **slider-bar customizer** so you can tune hue, saturation, lightness, or RGB live from the CLI.

## One-Command Install & Update

```bash
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/MeowHarness/main/install.sh | bash
```

Pass options after `bash -s --`: `--version vX.Y.Z`, `--prefix DIR`,
`--from-source`, or `--uninstall`. `MEH_INSTALL_DIR` can set the install
directory. Alternatively, use
`cargo install --git https://github.com/Slaviaaa2/MeowHarness.git --locked meh-cli`.

---

## Current usage

Run `cargo run -p meh-cli --` to open the TUI. Use `/login` to add an
OpenAI-compatible, Anthropic-compatible, Grok, Gemini, Claude CLI, Codex CLI, ACP, or custom
CLI provider. Select a template, enter an ID, endpoint or command, and model;
API templates also accept an optional key. The key is masked and saved in the
OS keyring, while the configuration is saved in `~/.meh/config.toml`. HTTP
providers are probed before saving. A custom CLI currently receives the prompt
as a single command argument. To sign in with ChatGPT, select ChatGPT OAuth in
`/login` and open the displayed link in a browser; the TUI remains responsive
while awaiting the callback. Encrypted-vault fallback in the TUI is not yet
connected.

`/providers` selects the provider and model for the current TUI session.
`/usage` displays live readings and reset logs. Claude CLI (`cedar_ember`) and
Codex/ChatGPT (`wham`) expose usage and reset tickets where available; redeem
with `meh usage --use-ticket <PROVIDER> --ticket-id <ID> --yes`. `/history`
displays recorded token totals. `meh -p --provider ID --model MODEL "prompt"` sends one
prompt; supported structured-conversation providers use the configured tool
policy, with interactive approval requests denied in print mode. `meh --acp`
serves ACP over stdio, and `meh mcp serve` provides status tools over stdio. MCP subagent
execution and session messaging require the respective `--allow-spawn` and
`--allow-session-send` server flags; each applies for that server's lifetime. ACP
provider permission requests in the TUI require explicit one-time approval;
Plan mode and non-interactive sessions deny them. Some capabilities described below are still product goals (for example,
Grok reset tickets); consult the task specifications for remaining work.

---

## Key Capabilities

- **One-Command Provider Onboarding (`/login`)**: Register OpenAI/Anthropic-compatible endpoints, Claude (`-p` / SDK), Sign in with ChatGPT (OAuth2 PKCE + OIDC), Codex CLI, Grok/xAI, Gemini, Ollama/vLLM, custom non-interactive CLIs, or external ACP agents.
- **Provider Matrix (`/providers`)**: Vertical list of providers paired horizontally with live connection status, cooldown timers, auth mode, and available models.
- **Usage, Quotas & Reset Tickets (`/usage`)**:
  - Poll API/CLI usage limits (5h session, 1w weekly, 1m monthly, RPM/TPM).
  - Trigger **Reset Tickets / Banked Resets / Promo Resets** (Claude, ChatGPT, Grok, etc.) directly from `/usage`.
  - View the **Reset & Recovery Event Log** (manual ticket resets, scheduled `5h`/`1w`/`1m` window resets, and **detected special/unexpected provider resets**).
- **Startup Availability & Live Recovery Alerts**:
  - Every startup reports which providers are **ready** (explicitly highlighting providers that **recovered since the previous session**) and which are **currently rate-limited**.
  - Mid-session background monitoring detects unexpected quota recovery and pops a **"Reset Occurred" (制限回復)** notification.
- **Usage Analytics & Token History (`/history`)**: Total tokens (input, output, cache read/write, reasoning), plan-covered vs. metered cost estimates, per-provider/model breakdowns, and session statistics.
- **Harness Essentials & Multi-Agent Ecosystem**:
  - Full tool-use loop (Read/Write/Edit/Glob/Grep/Shell) with permission modes (`ask`, `auto-edit`, `plan`, `full-auto`).
  - **Skills & Instructions**: Loads `~/.agents/` global skills/instructions + `~/.meh/` and `<project>/.meh/` (`MEOW.md`, `AGENTS.md`, `CLAUDE.md`, `skills/*/SKILL.md`).
  - **Autonomous `/goal` Mode**: Goal checklist with verification criteria, rate-limit-aware pause/resume, and multi-provider failover.
  - **Cross-Provider Subagents & Orchestration**: Spawn specialized subagents across different providers/models in parallel or pipelines.
  - **Cross-Session Coordination (`/sessions`)**: Discover, inspect, and message other currently running `meh` sessions via local IPC.
  - **ACP & MCP Native**: Run as both an **ACP Client & Server** (`meh --acp`) and an **MCP Client & Server** (`meh mcp serve`).

---

## Quick Start for Contributors & AI Agents

1. Read [AGENTS.md](./AGENTS.md) first for workspace rules, crate boundaries, and build/test commands.
2. Review the specifications in [`docs/`](./docs/SPEC.md):
   - [`docs/SPEC.md`](./docs/SPEC.md) — Product & functional requirements
   - [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md) — Rust crate graph, storage, security, async architecture
   - [`docs/PROVIDERS.md`](./docs/PROVIDERS.md) — Provider adapters, OAuth, usage polling, reset tickets & recovery detection
   - [`docs/TUI_DESIGN.md`](./docs/TUI_DESIGN.md) — Soft-pink default theme, `/theme` slider bars, `/providers`, `/usage`, `/history` UI specs
   - [`docs/COMMANDS.md`](./docs/COMMANDS.md) — CLI arguments & interactive slash commands
   - [`docs/ORCHESTRATION_AND_PROTOCOLS.md`](./docs/ORCHESTRATION_AND_PROTOCOLS.md) — `/goal`, subagents, cross-session IPC, `.agents`/`.meh`, ACP & MCP
   - [`docs/ROADMAP.md`](./docs/ROADMAP.md) & [`docs/tasks/`](./docs/tasks/) — Parallelizable implementation tickets (`T01`–`T12`)
3. Verify the workspace builds and passes tests:
   ```bash
   cargo check --workspace
   cargo test --workspace
   cargo run -p meh-cli -- --help
   ```

To connect a ChatGPT plan, run `meh login chatgpt` in a terminal and open the displayed authorization link. The callback uses a local loopback listener, and credentials are stored in the OS keyring. Then select an available model with `--model` or the provider selector. The command currently creates a provider named `chatgpt`; remove an existing configuration and its keyring credential before connecting a different account.
