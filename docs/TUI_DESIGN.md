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

### 1.2 Theme & Style Configuration (`[theme]`)
All `[theme]` fields use `#[serde(default)]` for 100% backwards compatibility with existing `config.toml` files. In addition to the 9 named presets (`sakura-blush`, `rose-quartz`, `peach-milk`, `midnight-sakura`, `matcha-cream`, `lavender-mist`, `ocean-breeze`, `amber-warm`, `monochrome`), you can configure appearance, borders, density, header height, spinner animation, labels, visibility flags, and optional `#RRGGBB` hex overrides:

```toml
[theme]
preset = "sakura_blush"
hue = 342
saturation = 68
lightness = 78
contrast_boost = 10
appearance = "auto"         # auto | dark | light (auto reads COLORFGBG)
border_style = "rounded"    # rounded | plain | double | thick | minimal
density = "comfortable"     # compact | comfortable | spacious
header_style = "full"       # full | minimal | hidden
spinner_style = "braille"   # braille | dots | sakura | cat | minimal
prompt_symbol = "❯"
user_label = "You"
assistant_label = "Meow"
show_footer_hints = true
show_timestamps = false
show_token_bar = true
# Optional #RRGGBB overrides (omit or set to none to derive from HSL):
# accent_hex = "#F4A6C1"
# surface_hex = "#1C1519"
```

- **Appearance**: `auto` detects dark vs. light terminal backgrounds via `COLORFGBG`; `dark` and `light` force that polarity.
- **Density**: `compact` removes blank lines between timeline entries; `comfortable` (default) adds 1 blank line; `spacious` adds 1 blank line plus extra padding.
- **Spinners**: `braille` (`⠋⠙⠹…`), `dots` (`·  ·· ···`), `sakura` (`✿❀✾❁`), `cat` (`=^･ω･^=`), `minimal` (`-\|/`).

---

## 2. Main Screen Layout

The main screen uses a compact borderless header, a frameless conversation timeline (reclaiming 2 columns and 2 rows), a docked inline approval/queue area above the composer, and a single-row status bar:

```text
 (=^･ω･^=) Meow Harness  claude-cli:claude-sonnet-4-5             ~/project
 Ask Me · 3 providers ready · ✨ 1 recovered since last session

  ✻ Welcome to Meow Harness
    cwd: ~/project · model: claude-cli:claude-sonnet-4-5 · [Ask Me]
    Shift+Tab cycle permissions · /model switch · /config · /theme · /help

▎ ❯ You
▎ Explain how ResetDetector works and add unit tests

  ● Meow
  I will inspect the ResetDetector state transitions...
  ╭─ rust
  │ pub enum ResetStatus { Ready, Limited, Recovered }
  ╰─
  ⏺ Read(crates/meh-providers/src/reset.rs)
    Read 142 lines
    … +139 lines (ctrl+o to expand)

  ↳ Queued (1): Run cargo test after editing · Esc edits
╭─ ⚠ Allow Shell? ─────────────────────────────────────────────────────────────╮
│ $ cargo test -p meh-providers                                                │
│ ❯ 1. Yes, allow once                                                         │
│   2. Yes, allow shell for this session                                       │
│   3. No, deny (Esc)                                                          │
│ ↑↓ select · Enter confirm · 1/2/3 · y/a/n · Esc deny · PgUp/PgDn scroll      │
╰──────────────────────────────────────────────────────────────────────────────╯
╭──────────────────────────────────────────────────────────────────────────────╮
│ ❯ Type a message, /command, or @file...                                      │
╰──────────────────────────────────────────────────────────────────────────────╯
 claude-cli:claude-sonnet-4-5 · Ask Me  Latest  12.4k tok  ? help · shift+tab mode · ctrl+o tools
```

- **Compact Header (`header_style`)**: `full` renders 2 borderless rows (title + active `provider:model` + `~`-shortened cwd on row 1; permission badge + provider/recovery summary on row 2); `minimal` renders 1 row (`title · provider:model · badge`); `hidden` renders 0 rows.
- **Frameless Timeline**:
  - **Welcome State**: Shown when the timeline is empty with workspace `cwd`, active `provider:model`, permission badge, and key/command tips.
  - **User Turns**: Left accent rail (`▎` in `accent_glow`) with `❯ <user_label>` header so prompts stand out immediately.
  - **Assistant Turns**: `● <assistant_label>` header followed by Markdown with framed code blocks (`╭─ <lang>` … `╰─`), `▎ ` blockquotes, bold headings, and `•` lists.
  - **Compact Collapsible Tool Cards**: `⏺ <Tool>(<summary>)` displays 1–2 summary lines and `… +N lines (ctrl+o to expand)` by default; `Ctrl+O` toggles compact vs. full expanded view live across all cards.
- **Queued Prompt Strip**: When busy with queued prompts, `↳ Queued (N): <first prompt> · Esc edits` appears above the composer. Pressing `Esc` with an empty composer pulls all queued prompts back into the composer for editing.
- **Docked Tool Approval Card**: Docks directly above the composer so the timeline remains visible above. Supports `↑`/`↓` (`←`/`→`, `j`/`k`, `Tab`) + `Enter`, `1`/`2`/`3`, `y`/`a`/`n`, `Esc` deny, and `PgUp`/`PgDn` preview scroll. Option 2 grants a session-only `Allow` override without writing to `config.toml`.
- **Composer & Status Bar**: Composer respects `prompt_symbol` and `border_style` (`rounded`, `plain`, `double`, `thick`, `minimal`). The 1-row status bar shows `provider:model · <badge>`, scroll position (`Latest` / `↑ N rows`), optional token bar (`show_token_bar`), and optional footer hints (`show_footer_hints`).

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

### 3.4 `/theme` — 3-Tab Theme & Style Customizer
```text
╭─────────────────────── Theme & Style (/theme) ───────────────────────────────╮
│ [Presets]  |  Colors (HSL)  |  Style & Layout                                │
│                                                                              │
│ ❯ [■■■] Sakura Blush    (sakura-blush)   [ACTIVE]                            │
│   [■■■] Rose Quartz     (rose-quartz)                                        │
│   [■■■] Peach Milk      (peach-milk)                                         │
│   [■■■] Midnight Sakura (midnight-sakura)                                    │
│   [■■■] Matcha Cream    (matcha-cream)                                       │
│                                                                              │
│ ←/→/Tab switch tab · ↑/↓ select · Enter edit/apply · r reset · Esc close     │
╰──────────────────────────────────────────────────────────────────────────────╯
```
- **3 Tabs**: **Presets** (9 named presets with color swatches), **Colors (HSL)** (`hue`, `saturation`, `lightness`, `contrast_boost` sliders + 8 optional `#RRGGBB` overrides), and **Style & Layout** (`appearance`, `border_style`, `density`, `header_style`, `spinner_style`, `prompt_symbol`, `user_label`, `assistant_label`, `show_footer_hints`, `show_timestamps`, `show_token_bar`).
- **2-Step Browse / Edit UX**: `←`/`→`/`Tab` switch tabs in browse mode; `↑`/`↓` navigate; `Enter` enters edit mode (live-previewing changes across the entire UI) and confirms/persists to `config.toml`; `Esc` discards the current edit and reverts the live preview; `r` resets the selected field (or the whole theme on Presets).
- **Live Agent Updates (`ThemeUpdated`)**: When the agent calls the built-in `update_ui_style` tool, the new `ThemeConfig` is persisted and emitted as a `ThemeUpdated` event, morphing the live TUI immediately and displaying a toast notification.

### 3.5 `/login` — Provider Onboarding Wizard
Step-by-step interactive modal:
1. Select Provider Template (`OpenAI-Compatible`, `Anthropic-Compatible`, `Claude -p / SDK`, `Sign in with ChatGPT`, `Codex CLI`, `Grok / xAI`, `Gemini`, `ACP Agent`, `Custom Non-Interactive CLI`).
2. Fill connection/auth fields (e.g. Base URL + API Key, OR trigger browser OAuth PKCE / Device Code for Sign in with ChatGPT, OR test CLI binary).
3. Live probe (`health_check` + `list_models`) with immediate feedback and save.

---

## 4. Post-`/quit` Session Summary

After exiting the TUI (`/quit`, `/exit`, `/q`, or `Ctrl+C`) and restoring the terminal, `meh` prints a concise session summary to stdout (controlled by `[general] show_exit_summary = true`, default `true`):

```text
✻ Meow Harness session summary
  Session     8f3a1c9e-4b2d-4c1a-9e0f-123456789abc
  Duration    12m 34s
  Directory   ~/project
  Model       openai:gpt-5
  Turns       6
  Tokens      48,200 total · in 31,000 · out 9,400 · cache read 6,200 · cache write 1,600 · reasoning 0
  Cost        ~$0.0421 (est.)
  By model    openai:gpt-5                4 turns     40,100 tok  ~$0.0421
              claude-cli:claude-sonnet    2 turns      8,100 tok  plan
  Resets      0
```

`Cost` reads `Covered by plan` when every request was plan-covered, or `~$X (est.) · N requests plan-covered` when mixed. The `By model` rows appear only when more than one model was used during the session. Disable with `meh config set general.show_exit_summary false` or `[general] show_exit_summary = false`.
