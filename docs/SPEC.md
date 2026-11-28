# Meow Harness (`meh`) — Master Product & Functional Specification

## 1. Vision & Goals

**Meow Harness (`meh`)** is a fast, lightweight, Rust-based AI coding & agent harness CLI. It combines the polished interactive terminal experience of Claude Code CLI with first-class multi-provider freedom:

1. **Zero-friction endpoint onboarding**: OpenAI-compatible and Anthropic-compatible API endpoints register cleanly just like built-in official providers.
2. **Official & non-API pathways**: Supports `claude -p` / Claude Agents SDK, **Sign in with ChatGPT** (OAuth 2.0 PKCE + OIDC delegated plan inference), Codex CLI, Grok/xAI, Gemini CLI/API, non-interactive CLI wrappers, and ACP-speaking agents.
3. **Quota transparency, Reset Tickets & Recovery awareness**: Tracks 5h / 1w / 1m limits, executes provider reset tickets (Claude, ChatGPT, Grok, etc.), logs every reset event, reports recovered vs. rate-limited providers on every startup, and notifies live when an unexpected reset occurs.
4. **Distinctive, customizable TUI**: Claude Code-style layout with a **Soft Pink (薄ピンク / Sakura Blush)** default palette and an interactive **slider-bar `/theme` editor**.
5. **Agentic ecosystem ready**: Built-in `/goal` autonomous mode, cross-provider subagents & orchestration, cross-session coordination, `.agents` + `.meh` skills/markdown support, plus native ACP & MCP client/server capabilities.

---

## 2. Core Functional Requirements

### 2.1 Provider Registration (`/login`) & Overview (`/providers`)
- **`/login`** launches an interactive wizard (also accessible via `meh login`) to add or re-authenticate a provider:
  - OpenAI-compatible API (`base_url`, optional API key, optional custom headers, automatic `/v1/models` probe)
  - Anthropic-compatible API (`base_url`, API key, `anthropic-version`, optional model override)
  - Claude (`claude -p` / Claude Agents SDK)
  - ChatGPT ("Sign in with ChatGPT" OAuth PKCE + OIDC, `chatgpt.tokens.use.direct`)
  - Codex CLI / Gemini CLI / Grok (xAI) / OpenRouter / Ollama / vLLM / llama.cpp
  - External ACP Agent (subprocess command + args speaking Agent Client Protocol)
  - Generic Non-Interactive CLI (templated stdin/arg prompt runner with JSON/text output parser)
- **`/providers`** displays:
  - **Left / vertical list**: Registered providers with active indicator, provider kind badge, and health icon.
  - **Right / horizontal panel**: Live status (`Ready`, `Recovered`, `RateLimited(countdown)`, `AuthExpired`, `Offline`), auth pathway, active/default model, latency, and **available models list** (switchable directly with `Enter` or `/model`).

### 2.2 Startup Availability & Live Reset Recovery Notifications
- **Previous-session state persistence**: On clean shutdown (and periodically via background state flush), `meh` saves the last known `ProviderStatus` snapshot to `~/.meh/runtime/last_session_providers.json` (and SQLite).
- **Startup Summary Banner**: On every launch (`meh`), `meh` checks/refreshes provider availability and prints a clear summary:
  - **Available / Ready providers**: Listed with model info.
  - **Newly Recovered providers** (`RecoveredSinceLastSession`): Providers that were rate-limited in the previous session and are now available again are explicitly highlighted (e.g., `✨ Claude (CLI) — 制限解除・利用可能になりました (前回セッションで制限中)`).
  - **Currently Rate-Limited providers**: Listed with remaining wait time (`あと 1h 23m`) and reset ticket availability if applicable.
- **Live Mid-Session Recovery Detection**:
  - Background poller + API response header watcher monitors active and rate-limited providers.
  - If a rate-limited provider unexpectedly regains capacity (before its scheduled ETA, or via an external/promo/provider-side reset), `meh` immediately triggers a **"Reset Occurred" (リセット発生)** toast notification in the TUI (or stderr notice in CLI) and records a `ResetEventKind::SpecialDetected` entry.

### 2.3 Usage Tracking, Reset Tickets & Reset Event Logs (`/usage`)
- **`/usage`** fetches and displays quota status across all enabled providers (via API headers, usage endpoints, or CLI status commands):
  - Rolling **5h session window**, **1w weekly window**, **1m monthly / billing window**, RPM/TPM/RPD bars where supported.
- **Reset Ticket Execution**:
  - For providers supporting reset tickets / banked resets / promo resets (e.g. Claude promo resets, ChatGPT banked/instant resets, Grok cooldown/ticket resets):
    - Displays remaining ticket count & eligibility state.
    - Allows selecting a provider and triggering the reset ticket (with confirmation dialog) via provider-specific API/CLI pathway, or recording manual web-triggered resets.
- **Reset & Recovery Event Log** (tab/pane inside `/usage` and `meh usage --logs`):
  - Filterable chronological log covering 4 typed categories:
    1. `ManualTicket`: User triggered a reset ticket or manual reset.
    2. `Scheduled5h`: Standard 5-hour window elapsed.
    3. `Scheduled1w`: Standard 1-week window elapsed.
    4. `Scheduled1m`: Standard 1-month / billing cycle elapsed.
    5. `SpecialDetected`: Unexpected/early reset or provider-side quota restoration detected by `meh`.

### 2.4 Statistics & Session History (`/history`)
- Displays aggregated and per-session telemetry from local SQLite:
  - Total tokens: **Input**, **Output**, **Cache Read**, **Cache Write**, **Reasoning**.
  - Breakdown by **Provider** and by **Model**.
  - Estimated metered API cost vs. subscription/plan-covered usage.
  - Session list (timestamp, working directory, turns, duration, resume action).

### 2.5 Theme & Visual Design (`/theme`)
- **Claude Code CLI-inspired layout**: Clean header/status strip, scrollable conversation & tool-call timeline, inline permission prompts, bottom prompt composer with `@file` and `/command` fuzzy autocomplete, subtle footer keybinds.
- **Default Theme**: **Sakura Blush (薄ピンク)** — soft pastel pink accents (`#F8BBD0` / `#F48FB1` / `#FCE4EC` tones tuned for dark & light terminals), gentle rose borders, legible off-white/charcoal body text.
- **Interactive Slider-Bar Customizer (`/theme`)**:
  - Live preview card + interactive horizontal slider bars (`Hue`, `Saturation`, `Lightness`, `Contrast`) navigable by arrow keys / `h`/`l` (fine & coarse step), plus quick preset pills (`Sakura Blush`, `Rose Quartz`, `Peach Milk`, `Midnight Sakura`).
  - Persists immediately to `~/.meh/config.toml`.

### 2.6 Harness Core, Skills, Goals, Cross-Session & Protocols
- **Tooling & Permissions**: `read_file`, `write_file`, `edit_file`, `glob`, `grep`, `shell`, `web_fetch` with permission modes (`ask`, `auto_edit`, `plan`, `full_auto`).
- **Skills & Markdown Instructions**:
  - Global `~/.agents/skills/*/SKILL.md` and `~/.agents/`
  - Global `~/.meh/MEOW.md`, `~/.meh/skills/*/SKILL.md`, `~/.meh/commands/*.md`
  - Project `<repo>/.meh/MEOW.md`, `<repo>/.meh/skills/*/SKILL.md`, plus compatibility with `AGENTS.md`, `CLAUDE.md`, `.claude/skills/`.
- **`/goal`**: Goal-driven autonomous execution loop with persistent checklist, verification command/criteria, rate-limit-aware auto-failover across providers, and optional auto-resume when a rate limit resets.
- **Cross-Provider Subagents & Orchestration**: Spawn parallel or staged subagents pinned to different providers/models (e.g., Claude for planning, ChatGPT for review, local vLLM for bulk code search), with optional git worktree isolation.
- **Cross-Session Coordination (`/sessions`)**: Discover active `meh` processes via `~/.meh/sessions/*.sock` + metadata lockfiles, inspect their status/cwd/current task, and send messages or handoffs between live sessions.
- **ACP & MCP**:
  - **ACP Client**: Run external ACP agents as providers or subagents.
  - **ACP Server (`meh --acp`)**: Expose `meh` to IDEs/orchestrators over Agent Client Protocol.
  - **MCP Client**: Connect external MCP servers (`stdio` / HTTP Streamable) from `.meh/mcp.json` or `.mcp.json`.
  - **MCP Server (`meh mcp serve`)**: Expose `meh` tools, cross-session messaging, and subagent delegation over MCP.
