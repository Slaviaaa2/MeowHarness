# Meow Harness (`meh`) — TUI Design & Sakura Pink Theme Specification

## 1. Visual Identity: Claude Code Ergonomics + Sakura Blush (薄ピンク)

The TUI adopts the crisp, high-signal, minimal-chrome layout popularized by Claude Code CLI, wrapped in a gentle **Sakura Blush (薄ピンク)** color system that stays easy on the eyes for long coding sessions.

### 1.1 Default Palette (`sakura_blush`)
Computed dynamically via `ThemeConfig::to_palette()` from default HSL `(H=342, S=68, L=78)`:

| Token | Default Hex (Dark Term) | Default Hex (Light Term) | Usage |
| --- | --- | --- | --- |
| `accent` | `#F4A6C1` | `#D85C8A` | Active borders, prompt `>`, active tab, primary badges |
| `accent_soft` | `#FAD2E0` | `#F4B8CE` | Subheadings, secondary highlights, subtle dividers |
| `accent_glow` | `#FFE5EE` | `#8F2952` | User prompt highlight, "Meow Harness" title badge |
| `border` | `#7A4F60` | `#E3A8BD` | Card & modal frames |
| `border_focused` | `#F4A6C1` | `#C74B7A` | Focused pane / modal border |
| `surface` | `#1C1519` (or `Reset`) | `#FFF7FA` | Modal background |
| `text_primary` | `#F8EEF2` | `#2B1B22` | Primary prose & code |
| `text_muted` | `#A98F99` | `#846371` | Timestamps, token counts, hints |
| `success` | `#9CE5B4` | `#237A4B` | Ready status, recovered badge |
| `warning` | `#F9D58B` | `#A66A00` | Approaching quota limit (>80%) |
| `error` | `#F58FA3` | `#C02848` | Rate-limited / error badge |
| `recovery_toast` | `#FFD1E6` on `#3D1F2D` | `#6E183C` on `#FFE3EF` | Live unexpected reset notification banner |

---

## 2. Main Screen Layout

```text
+------------------------------------------------------------------------------+
| (=^･ω･^=) Meow Harness (meh)  | claude-cli:claude-sonnet-4-5 | ~/project     |
+------------------------------------------------------------------------------+
| [Startup Availability]                                                       |
|  OK  Ready: chatgpt-oauth (gpt-5.4), local-vllm (qwen3-coder-32b)            |
|  ✨  Recovered since last session: claude-cli (5h window cleared!)           |
|  ⏳  Limited: grok-xai (resets in 42m | 1 reset ticket available -> /usage)  |
+------------------------------------------------------------------------------+
| > Explain how ResetDetector works and add unit tests                         |
|                                                                              |
| * Thinking...                                                                |
| * Read(crates/meh-providers/src/reset.rs)                                    |
|   I will inspect the ResetDetector state transitions...                      |
|                                                                              |
| +--------------------------------------------------------------------------+ |
| | ✨ RESET OCCURRED: grok-xai capacity restored unexpectedly! (/usage)     | |
| +--------------------------------------------------------------------------+ |
+------------------------------------------------------------------------------+
| > Type a message, /command, or @file...                                      |
+------------------------------------------------------------------------------+
| Mode: Ask | Goal: Idle | Agents: 0 | Tokens: 12.4k | /help /usage /theme     |
+------------------------------------------------------------------------------+
```

---

## 3. Specialized Views & Modals

### 3.1 `/providers` — Vertical Providers + Horizontal Status & Models
- **Left Pane (34% width)**: Vertical scrollable list of all registered providers:
  - Status dot (`●` green = ready, `✨` pink = recovered, `⏳` amber/red = limited, `○` gray = disabled/offline).
  - Provider display name + kind tag (`[OpenAI-Compat]`, `[Claude CLI]`, `[ChatGPT OAuth]`, `[ACP]`).
- **Right Pane (66% width, horizontally paired)**:
  - **Status Header**: Live state, auth pathway, latency, rate-limit countdown if limited, reset ticket count.
  - **Available Models List**: Horizontal/grid or scrollable table of models for the selected provider (`id`, `context_window`, `tools/vision/reasoning` capability badges, `[DEFAULT]` marker).
  - **Keybinds**: `←` / `→` / `Tab` = switch Providers ↔ Models panes, `Enter` = focus models / set active provider & model; on Providers pane: `e` = edit Display name / Base URL / Default model, `t` = enable/disable, `d` = delete (2-step confirm), `a` = add via `/login`.

### 3.2 `/usage` — Quotas, Reset Tickets & Reset Event Log
Two tabs (`[1] Quotas & Tickets` | `[2] Reset Event Log`):
- **Tab 1 (`Quotas & Tickets`)**:
  - Per-provider quota bars (5h session, 1w weekly, 1m monthly, RPM/TPM) rendered with pink progress bars (`[████████░░] 78%`).
  - Reset Ticket section per eligible provider (`Claude`, `ChatGPT`, `Grok`, etc.): shows available tickets (`Available: 2 banked resets`) and `[r] Use Reset Ticket` action with confirmation modal.
  - `[R] Refresh All` re-polls APIs/CLIs immediately.
- **Tab 2 (`Reset Event Log`)**:
  - Chronological table of reset events with filter pills (`All`, `Manual Ticket`, `5h`, `1w`, `1m`, `Special/Unexpected`).
  - Columns: `Timestamp`, `Provider`, `Event Type`, `Window`, `Details`.

### 3.3 `/history` — Token & Cost Analytics
- **Top Summary Cards**: Total Input, Output, Cache Read/Write, Reasoning tokens, Total Sessions, Estimated Cost vs. Plan-Covered Savings.
- **Middle Breakdown**: Bar chart / sparkline of daily usage + Per-Provider & Per-Model table.
- **Bottom Session List**: Past sessions (`Date`, `CWD`, `Title`, `Tokens`, `Provider`) with `Enter` to resume/inspect.

### 3.4 `/theme` — Interactive Slider-Bar Color Customizer
```text
+----------------------- Theme Customizer (/theme) ----------------------------+
| Presets: [Sakura Blush*]  [Rose Quartz]  [Peach Milk]  [Midnight Sakura]     |
|                                                                              |
| > Hue        [==============================o-----]  342 deg (Sakura Pink)   |
|   Saturation [=========================o----------]   68 %                   |
|   Lightness  [=============================o------]   78 %                   |
|   Contrast   [======o-----------------------------]   10 %                   |
|                                                                              |
| Live Preview:                                                                |
|   (=^･ω･^=) Meow Harness  |  ● Ready  |  ✨ Reset Occurred!                  |
|                                                                              |
| [Up/Down] Select Slider  [Left/Right] -/+1  [Shift+Left/Right] -/+10         |
| [1-4] Preset  [r] Reset to Sakura Blush  [Enter] Save  [Esc] Cancel           |
+------------------------------------------------------------------------------+
```

### 3.5 `/login` — Provider Onboarding Wizard
Step-by-step interactive modal:
1. Select Provider Template (`OpenAI-Compatible`, `Anthropic-Compatible`, `Claude -p / SDK`, `Sign in with ChatGPT`, `Codex CLI`, `Grok / xAI`, `Gemini`, `ACP Agent`, `Custom Non-Interactive CLI`).
2. Fill connection/auth fields (e.g. Base URL + API Key, OR trigger browser OAuth PKCE / Device Code for Sign in with ChatGPT, OR test CLI binary).
3. Live probe (`health_check` + `list_models`) with immediate feedback and save.
