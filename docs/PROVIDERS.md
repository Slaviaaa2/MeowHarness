# Provider Integrations, Usage Monitoring & Reset Recovery Specification

## 1. Unified `ProviderAdapter` & `UsageTracker` Model

Every backend — whether a cloud REST API, a local OpenAI-compatible server, an OAuth-delegated ChatGPT account, a subprocess CLI (`claude -p`, `codex`), or an ACP agent — implements the same core traits in `crates/meh-providers`:

- **`ProviderAdapter`**:
  - `config()` — Provider configuration (`id`, `display_name`, `ProviderKind`, `AuthMethod`, `default_model`, `base_url` / `command`).
  - `health_check()` — Non-destructive check returning `ProviderStatus`.
  - `list_models()` — Dynamic discovery (`/v1/models`, CLI/catalog) with fallback to configured/known models.
  - `complete(...)` / `complete_streamed(...)` / `complete_conversation*` — Completion and tool-calling execution returning `CompletionResponse` with token usage and rate-limit handling.
- **`UsageTracker`** (optional capability per provider):
  - `fetch_usage()` — Queries API rate-limit headers, provider usage endpoints, or CLI `/usage` / status output to build `UsageSnapshot`.
  - `use_reset_ticket(ticket_id)` — Executes a reset ticket action when supported by the provider and returns the updated `UsageSnapshot`. Note: external providers without a documented reset-ticket API are not called; `meh usage --record-ticket` and `/usage record-ticket` only record externally used tickets locally.

---

## 2. Supported Provider Pathways

| `ProviderKind` | Auth Pathway | Execution Transport | Usage / Reset Support |
| --- | --- | --- | --- |
| `OpenAiCompat` | Bearer API key (or none for local) | HTTP SSE (`/v1/chat/completions` or `/v1/responses`) | Response headers (`x-ratelimit-*`), `429 Retry-After` |
| `AnthropicCompat` | `x-api-key` / Bearer | HTTP SSE (`/v1/messages`) | `anthropic-ratelimit-*` headers, `429` |
| `ClaudeCli` | Existing `claude` login / `ANTHROPIC_API_KEY` | `claude -p --output-format stream-json` / Claude Agents SDK | 5h + 1w session/weekly windows, auto-resume / promo reset ticket |
| `ChatGptOAuth` | **Sign in with ChatGPT** (OAuth 2.0 PKCE + OIDC, `https://auth.openai.com/api/accounts/authorize`, scope `chatgpt.tokens.use.direct`) | OpenAI Responses API (`chatgpt-plan` delegated inference) | 5h + 1w pools, **Banked / Instant Reset Tickets** |
| `CodexCli` | `codex` CLI session (`Sign in with ChatGPT` or API key) | `codex exec` / non-interactive JSON stream | Codex 5h + weekly pool + reset status |
| `Grok` | xAI API key or Grok session | xAI API (`/v1/chat/completions` / `/v1/responses`) | Rolling cooldown window + ticket/boost tracking |
| `Gemini` | API key (`CredentialStore`) | OpenAI-compatible HTTP wrapper (`https://generativelanguage.googleapis.com/v1beta/openai` by default) | No live quota windows unless endpoint returns `x-ratelimit-*` headers; `429 Retry-After` |
| `AcpAgent` | `AuthMethod::None` (delegated to agent) | `agent-client-protocol` stdio JSON-RPC | Agent-reported status & errors (no live quota windows) |
| `CustomCli` | Environment / CLI managed | Configurable command template (`{{prompt}}`, `{{model}}`, `{{system_prompt}}`) | Exit code + stderr regex rate-limit matcher |

### 2.1 Easy Custom OpenAI / Anthropic Endpoint Onboarding (`/login`)
Registering a custom OpenAI-compat or Anthropic-compat endpoint via `/login`:
1. Choose template (`OpenAI compatible`, `Anthropic compatible`, `Grok`, etc.).
2. Enter provider ID, Base URL (e.g. `http://127.0.0.1:8000/v1`, without userinfo/query/fragment), optional API key, and default model.
3. `meh` stores any secret in `CredentialStore` (never `config.toml`), probes the provider (`health_check()`), and saves it to `config.toml`. On failure, any stored secret is cleaned up.

### 2.2 "Sign in with ChatGPT" OAuth Flow (`ChatGptOAuth`)
1. Discover OIDC metadata from `https://auth.openai.com/.well-known/openid-configuration`.
2. Generate PKCE `code_verifier` / `code_challenge` (S256) and random `state`.
3. Start ephemeral localhost callback listener (triggered via `meh login chatgpt` or `/login` -> `ChatGPT OAuth`).
4. Request scopes `openid profile email offline_access chatgpt.tokens.use.direct`.
5. Exchange code at `https://auth.openai.com/api/accounts/oauth/token`.
6. Store `access_token`, `refresh_token`, `expires_at`, and user identity (`sub`, `email`) in `CredentialStore`.
7. Auto-refresh tokens transparently before expiry.

### 2.3 Gemini (`Gemini`)
`GeminiAdapter` in `crates/meh-providers/src/compat.rs` wraps `OpenAiCompatAdapter` with `ProviderKind::Gemini`:
- **Base URL**: Optional in `/login` -> `Gemini`; defaults to `https://generativelanguage.googleapis.com/v1beta/openai`.
- **Authentication**: API key stored in `CredentialStore` (`AuthMethod::ApiKey` when provided).
- **Quota & Usage**: Does not fabricate quota numbers. Because it uses the OpenAI-compatible HTTP endpoint, live quota windows are only populated if the endpoint returns standard `x-ratelimit-*` headers; otherwise `/usage` and `meh usage` honestly report `no live quota data`. Rate-limit `429` responses with `Retry-After` are still tracked as inference limits.

### 2.4 ACP Agent (`AcpAgent`)
Registering an external ACP-compatible agent via `/login` -> `ACP`:
- **Command & Model**: Agent command is required; it is split on whitespace into the program and its arguments (e.g. `npx some-agent --acp`) without shell evaluation. Default model is optional.
- **Authentication**: Uses `AuthMethod::None` — no secret is requested or stored in `CredentialStore`, as the spawned agent manages its own authentication.
- **Health Probe**: On registration, `meh` spawns/probes the agent and polls `health_check()` briefly until `ProviderStatus::Ready` before saving to `config.toml`.
- **Runtime**: Communicates over stdio JSON-RPC via `agent-client-protocol`; does not expose live quota windows.

---

### Claude CLI usage and reset tickets

Claude CLI usage reads `GET /api/oauth/usage?cedar_ember=1&skip_spend=1`, including session and weekly windows and eligible reset grants. Redemption calls `POST /api/organizations/{org}/reset_rate_limits`. Credentials come from `$CLAUDE_CONFIG_DIR` (or `~/.claude/.credentials.json`) and `~/.claude.json`. On macOS, Keychain-backed Claude logins are not file-readable by this integration, so usage and ticket redemption may be unavailable.

### Codex CLI / ChatGPT OAuth usage and reset tickets

The integration reads Codex OAuth credentials from `${CODEX_HOME:-~/.codex}/auth.json` and uses ChatGPT's `wham/usage` and `wham/rate-limit-reset-credits` endpoints; redemption posts to `wham/rate-limit-reset-credits/consume`. The ChatGPT OAuth provider uses the token stored by `meh login chatgpt` in the OS credential store instead of `auth.json`. Usage windows are still shown when the reset-credit listing is unavailable. Redemption retries are coordinated idempotently by `ResetCreditCoordinator`.

These Claude and ChatGPT endpoints are unofficial and undocumented; providers may change or remove them at any time.

## 3. Startup Availability & Recovery Detection State Machine

### 3.1 Startup Diff Check
On `meh` startup (and in `meh providers` / `meh usage`):
1. Load `previous_snapshot` from `~/.meh/runtime/last_session_providers.json` and restore any recorded inference rate limits.
2. Probe enabled providers.
3. For each provider, compute `StartupProviderState`:
   - `Ready` — Was ready/unknown before, ready now.
   - `RecoveredSinceLastSession { previous_window }` — **Was `RateLimited` in previous session, and is now `Ready`!**
   - `StillRateLimited { window, remaining_secs, has_reset_ticket }` — Still blocked.
   - `NewlyRateLimited { window, remaining_secs }` — Available last session, currently limited.
   - `NeedsAttention(reason)` — Auth expired or offline/unreachable.
4. For every `RecoveredSinceLastSession`, log a `ResetEvent` (`Scheduled5h` / `Scheduled1w` / `Scheduled1m` if past the recorded `reset_at`, or `SpecialDetected` if recovered early) to SQLite.

### 3.2 Mid-Session Live Recovery Watcher (`ResetDetector`)
During an active session:
- Any `429` / rate-limit error transitions the provider to `RateLimited { window, reset_at, detected_at }`.
- The background polling loop periodically checks rate-limited providers and tests whether `now >= reset_at` or a probe/usage check reports capacity restored **before** `reset_at`:
  - **Normal expiry (`now >= reset_at`)**: Emits `ResetEventKind::Scheduled5h` / `Scheduled1w` / `Scheduled1m`.
  - **Sudden / Unexpected recovery (`now < reset_at` or unknown ETA restored)**: Emits `ResetEventKind::SpecialDetected` + high-visibility **"Reset Occurred! (突然の制限回復)"** toast notification in the TUI (and triggers `/goal` auto-resume if waiting).
  - **Manual ticket used / recorded**: Emits `ResetEventKind::ManualTicket` with ticket details.

Custom CLI templates may use `{{system_prompt}}` to receive discovered instructions separately. If it is omitted, those instructions are prepended to `{{prompt}}`. Each template entry remains a single argument and is not evaluated by a shell.
