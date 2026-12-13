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
- **Live Activity Pills & Animation Tick**: While background work is active, compact live pills appear in the header (`● 2 agents · /agents`, `● 1 shell (1 waiting) · /shells`). The TUI animates on a **100ms tick** while any subagent or shell is running or waiting. All pill, status icon, modal, and border colors are read from the active `/theme` `ThemePalette` (never hardcoded).
- **Frameless Timeline**:
  - **Welcome State**: Shown when the timeline is empty with workspace `cwd`, active `provider:model`, permission badge, and key/command tips.
  - **User Turns**: Left accent rail (`▎` in `accent_glow`) with `❯ <user_label>` header so prompts stand out immediately.
  - **Assistant Turns**: `● <assistant_label>` header followed by Markdown with framed code blocks (`╭─ <lang>` … `╰─`), `▎ ` blockquotes, bold headings, and `•` lists.
  - **Compact Collapsible Tool Cards**: `⏺ <Tool>(<summary>)` displays 1–2 summary lines and `… +N lines (ctrl+o to expand)` by default; `Ctrl+O` toggles compact vs. full expanded view live across all cards.
- **Queued Prompt Strip**: When busy with queued prompts, `↳ Queued (N): <first prompt> · Esc edits` appears above the composer. Pressing `Esc` with an empty composer pulls all queued prompts back into the composer for editing.
- **Docked Tool Approval Card**: Docks directly above the composer so the timeline remains visible above. Supports `↑`/`↓` (`←`/`→`, `j`/`k`, `Tab`) + `Enter`, `1`/`2`/`3`, `y`/`a`/`n`, `Esc` deny, and `PgUp`/`PgDn` preview scroll. Option 2 grants a session-only `Allow` override without writing to `config.toml`.
- **Modal Text Fields** (`/login`, `/secrets`, `/providers` edit, `/model` filter, `/connect`, `/config`, `/theme` hex, `/shells`, `/agents`, `/sessions`): bracketed paste goes into the focused field (line breaks flattened, surrounding whitespace such as a copied trailing newline trimmed). `Ctrl+V` reads the system clipboard for terminals that send the chord instead of pasting (GNOME Terminal / Cinnamon, Konsole, kitty, …): a built-in X11 / Wayland (data-control) / macOS / Windows client first, then `wl-paste`, `xclip`, `xsel`, `pbpaste` or PowerShell, recovering a `WAYLAND_DISPLAY` / `DISPLAY` stripped by tmux or IDE terminals; over SSH without X forwarding the toast points to the terminal's own paste, `Ctrl+U` clears the field and `Ctrl+W` deletes the previous word. Other `Ctrl`/`Super` chords never type their letter into a field. `Tab` / `Shift+Tab` cycle form fields. `Ctrl+V` in the composer and the secret prompt pastes from the clipboard too.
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

The form opens with an unused Provider ID (`openai`, `anthropic`, `openai-2`, …) and the template's suggested model prefilled; API templates focus the API key field, so pasting a key and pressing `Enter` is enough. A failed probe keeps the key in the form for a retry (it is zeroized when the form closes). Hidden values render as `•••  (N chars)` so a paste is visibly confirmed.

### 3.6 `/shells` — Background Shells (2-Pane Modal)
Aliases: `/sh`, `/bg`, `/tasks`.

```text
╭──────────────────── Background Shells (/shells) ─────────────────────────────╮
│ Shells                    │ Output Log (sh-1 · cargo test)      [Auto-follow]│
│ ❯ ⠋ sh-1  cargo test      │    Compiling meh-core v0.1.0                     │
│   ⏳ sh-2  npm run dev    │     Finished `test` profile [unoptimized]        │
│   ✓ sh-3  git status      │      Running unittests src/lib.rs                │
│                           │                                                  │
│                           │ [truncated: oldest output dropped (>64 KiB)]     │
├───────────────────────────┴──────────────────────────────────────────────────┤
│ ←/→/Tab pane · ↑/↓ select/scroll · n/r run · i stdin · k/x kill · d rm · Esc │
╰──────────────────────────────────────────────────────────────────────────────╯
```

- **Left Pane (`Shells`)**: Scrollable list of background shells (`sh-1`, `sh-2`, …) with status icons:
  - `⠋ Running` — Process is actively running.
  - `⏳ Waiting` — Alive with no output for ≥3s, or a prompt-like trailing line without a newline after ~0.5s idle (e.g., awaiting stdin or an idle server).
  - `✓ Exited(0)` / `✗ Exited(n)` — Process exited cleanly or with a non-zero exit code.
  - `⊘ Killed` — Process group terminated.
- **Right Pane (`Output Log`)**: Live output stream with **auto-follow** enabled by default (scrolling up pauses auto-follow; `End` resumes). Output is kept in a bounded **64 KiB** buffer (oldest output dropped and marked truncated) with active secret values scrubbed before storage or display.
- **Inline Prompts & 2-Step Confirms**: `n`/`r` opens an inline command prompt (`Enter` launches, `Esc` discards); `i` opens an inline stdin prompt for the selected running/waiting shell; `k`/`x` requires a 2-step confirmation before killing the entire process group. All colors come from `ThemePalette`.

| Key | Action |
| --- | --- |
| `←` / `→` / `Tab` | Switch focus between `Shells` and `Output Log` panes |
| `↑` / `↓` | Select shell (left pane) or scroll output line-by-line (right pane) |
| `PgUp` / `PgDn` | Fast-scroll output log |
| `Home` / `End` | Jump to top or bottom of output log (resumes auto-follow at `End`) |
| `n` / `r` | Run a new background shell (inline prompt: `Enter` launch, `Esc` discard) |
| `i` | Send stdin input to the selected running/waiting shell |
| `k` / `x` | Kill selected shell's process group (2-step confirm) |
| `d` | Remove a finished shell entry |
| `Esc` | Discard active inline prompt/confirm, or close the modal |

### 3.7 `/agents` — Live Subagents (2-Pane Modal)
Alias: `/subagents`.

```text
╭────────────────────── Live Subagents (/agents) ──────────────────────────────╮
│ Runs                      │ Output Inspector (sa-1 · codex:gpt-5) [Auto-follow]│
│ ❯ ⠋ sa-1  reviewer        │ Role: reviewer · Worktree: .meh/worktrees/sa-1   │
│     codex:gpt-5 · 14s     │ Elapsed: 14.2s · Tokens: 3.1k · Est: $0.008      │
│   ✓ sa-2  researcher      │ ──────────────────────────────────────────────── │
│     claude-cli:sonnet     │ Reviewing diff in crates/meh-tui/src/app.rs...   │
├───────────────────────────┴──────────────────────────────────────────────────┤
│ ←/→/Tab pane · ↑/↓ select/scroll · n/a spawn · c/x cancel · i insert · d rm  │
╰──────────────────────────────────────────────────────────────────────────────╯
```

- **Left Pane (`Runs`)**: Scrollable list of subagent runs (`sa-1`, …) showing role, `provider:model`, elapsed time, and status icon (`⠋ Running`, `✓ Completed`, `✗ Failed`, `⊘ Cancelled`).
- **Right Pane (`Output Inspector`)**: Live output with **auto-follow**, elapsed time, token usage, estimated cost (recorded to SQLite session history), and optional `.meh/worktrees/` git worktree path.
- **Inline Spawn Form & Toasts**: `n`/`a` opens an inline **Spawn Subagent** form (`Provider:Model`, `Role`, `Prompt`, and worktree toggle; `Tab` moves fields, `Enter` launches, `Esc` discards). Completion and failure toasts appear on the main screen. All colors come from `ThemePalette`.

| Key | Action |
| --- | --- |
| `←` / `→` / `Tab` | Switch focus between `Runs` and `Output Inspector` panes |
| `↑` / `↓` | Select run (left pane) or scroll output line-by-line (right pane) |
| `PgUp` / `PgDn` | Fast-scroll output inspector |
| `Home` / `End` | Jump to top or bottom of output (resumes auto-follow at `End`) |
| `n` / `a` | Open inline Spawn Subagent form (`Tab` fields, `Enter` launch, `Esc` discard) |
| `c` / `x` | Cooperatively cancel selected running run (2-step confirm; late result discarded) |
| `i` | Insert selected completed run's output into the main conversation (timeline + model context for the next turn) |
| `d` | Remove a finished run entry (2-step confirm) |
| `Esc` | Discard active form/confirm, or close the modal |

### 3.8 `/connect` — Connector Hub
Aliases: `/conn`, `/integrations`.

```text
╭─────────────────────── Connector Hub (/connect) ─────────────────────────────╮
│  Tools (MCP)   [Apps]   Agents (ACP)   Remotes (VPS)                         │
│ ╭ Use Meow Harness from… ────────────────╮╭ Detail ─────────────────────────╮│
│ │› T3 Code        ACP agent      ✓ set up ││ T3 Code                         ││
│ │  Zed            ACP agent      not set up│ Runs meh as: ACP agent          ││
│ │  JetBrains IDEs ACP agent      not set up│ Launch: ~/.local/bin/meh --acp  ││
│ │  OpenCode       MCP server     not set up│ Settings: ~/.t3/userdata/…      ││
│ │  Orca           terminal agent manual   ││ ✓ Set up · d removes it         ││
│ │  Other ACP client ACP agent    manual   ││ meh --acp test: ✓ ACP v1 …      ││
│ ╰─────────────────────────────────────────╯╰─────────────────────────────────╯│
│ ←/→ tabs · ↑/↓ select · Enter set up · d remove · c show config · t test …   │
╰──────────────────────────────────────────────────────────────────────────────╯
```

- **Tabs by direction**: `Tools (MCP)` (MCP servers meh calls) | `Apps` (apps that run meh) | `Agents (ACP)` (agents meh drives) | `Remotes (VPS)`. Each app row states how that app runs meh — `ACP agent` (`meh --acp`), `MCP server` (`meh mcp serve`), or `terminal agent` (`meh`) — instead of lumping every external tool under "ACP". 2-pane list + detail layout; all colors come from `UiPalette` (zero hardcoded `Color::*`); every write needs a **2-step confirmation**.
- **Badges**: MCP entries show `✓ Configured` / `Available`, detected runtime (`uvx`/`npx`), and target scope (`Global` / `Project`); apps show `✓ set up` / `not set up` / `manual` (and warn when the registered command is a different `meh` binary); Remotes show `Ask` / `ReadOnly` / `Allow` mode badges, `enabled` status, and last SSH test result.

| Scope / Tab | Key | Action |
| --- | --- | --- |
| Global (modal) | `←` / `→` / `Tab` / `BackTab` | Switch tabs when no inline form or confirmation is open |
| Global (modal) | `↑` / `↓` | Select entry in the list |
| Global (modal) | `Esc` | Cancel active inline form or confirmation first; otherwise close modal |
| `Tools (MCP)` | `Enter` | Open the add confirmation for the selected preset |
| `Tools (MCP)` | `s` | Toggle target scope (`Global ~/.meh/mcp.json` ↔ `Project .meh/mcp.json`) |
| `Tools (MCP)` | `n` | Open inline Custom MCP form (`name`, `command`/`url`) |
| `Tools (MCP)` | `d` | Remove configured MCP server (2-step confirm) |
| `Tools (MCP)` | `t` | Test / reconnect MCP servers live |
| `Tools (MCP)` | `i` | Toggle optional prerequisite install inside the add confirmation |
| `Tools (MCP)` | `u` | Edit custom HTTP bridge URL for `unity` |
| `Apps` | `Enter` | Write `meh` into the app's settings (2-step confirm, `.bak` backup); for Orca / other ACP clients, post the manual steps to the timeline |
| `Apps` | `d` | Remove the `meh` entry from the app's settings (2-step confirm) |
| `Apps` | `c` | Post the app's settings entry / manual values to the timeline |
| `Apps` | `t` | Run a live ACP v1 `initialize` handshake against `meh --acp` (ACP apps only) |
| `Agents (ACP)` | `n` | Open inline Add ACP Agent form (`id`, `command args`) |
| `Agents (ACP)` | `d` | Remove the ACP agent provider (2-step confirm) |
| `Remotes (VPS)` | `n` | Open inline Add Remote form (`id`, `user@host`, `port`, `identity_file`, `mode`) |
| `Remotes (VPS)` | `m` | Cycle `access_mode` (`Ask` → `ReadOnly` → `Allow`, with warning confirm when entering `Allow`) |
| `Remotes (VPS)` | `t` | Run live SSH `BatchMode` connectivity test |
| `Remotes (VPS)` | `d` | Remove remote (2-step confirm) |
| Confirm bar | `Enter` / `y` · `Esc` / `n` | Confirm / cancel the pending 2-step action (with the Unity URL input open, the first `Esc` closes the input) |
| Detail pane | `PgUp` / `PgDn` | Scroll the right-hand detail panel |

- **Forms**: `Tab` / `↑` / `↓` move between fields, paste is supported, `Enter` validates and saves, `Esc` discards. Invalid input (e.g. a remote target such as `-oProxyCommand=x@host`, port `0`, a bad MCP name) is shown inline and nothing is sent. Duplicate custom MCP names (same scope), ACP agent ids, and remote ids are rejected instead of silently overwritten. Custom stdio commands are split on whitespace (quoted arguments are not supported; use `meh connect mcp add-custom --arg` for those).
- **Slash shortcuts**: `/connect mcp add <preset>`, `/connect app setup|remove <app>`, `/connect agent remove <id>` and `/connect remote remove <id>` open the modal with the matching confirmation pre-opened (`/connect agent add` opens the form); `/connect app test` and `/connect remote test <id>` run immediately and report via the modal/timeline.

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
