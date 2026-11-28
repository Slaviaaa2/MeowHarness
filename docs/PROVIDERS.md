# Providers, Usage Monitoring & Reset Recovery

## 1. Core Traits (`crates/meh-providers`)

- **`ProviderAdapter`**: Unified interface for `config()`, `health_check()`, `list_models()`, and `complete*()` (including streaming and multi-turn tool calls where supported).
- **`UsageTracker`**: Optional capability providing `fetch_usage() -> UsageSnapshot` and `use_reset_ticket(ticket_id) -> UsageSnapshot`. Providers without live quota sources never fabricate numbers; `/usage` and `meh usage` report `no live quota data`.

---

## 2. Supported Providers

| `ProviderKind` | Auth | Transport | Usage & Reset Support |
| --- | --- | --- | --- |
| `OpenAiCompat` | Bearer key (or none) | HTTP SSE (`/chat/completions`) | `x-ratelimit-*` headers, `429 Retry-After` |
| `AnthropicCompat` | `x-api-key` / Bearer | HTTP SSE (`/messages`) | `anthropic-ratelimit-*` headers, `429` |
| `ClaudeCli` | Local `claude` OAuth / CLI | `claude -p --output-format stream-json` | `cedar_ember` 5h/7d windows & reset tickets |
| `ChatGptOAuth` | Browser OAuth PKCE + OIDC | OpenAI Responses API (`chatgpt-plan`) | `wham` 5h/7d/1m windows & banked reset credits |
| `CodexCli` | Local `codex` auth | `codex exec` | `wham` 5h/7d/1m windows & banked reset credits |
| `Grok` | xAI API key | OpenAI-compat (`https://api.x.ai/v1`) | `x-ratelimit-*` headers, `429 Retry-After` |
| `Gemini` | API key | OpenAI-compat (`https://generativelanguage.googleapis.com/v1beta/openai`) | `x-ratelimit-*` headers (if returned), `429 Retry-After` |
| `AcpAgent` | `None` (delegated) | ACP v1 stdio JSON-RPC | Health/readiness probe (no quota windows) |
| `CustomCli` | CLI / env managed | Templated argv (`{{prompt}}`, `{{model}}`, `{{system_prompt}}`) | No quota windows |

### Onboarding Notes
- **Secrets**: Stored via `CredentialStore` (OS keyring), never in `config.toml`. On failed `/login` probe, newly written secrets are rolled back.
- **ChatGPT OAuth**: Discovers OIDC config at `https://auth.openai.com/.well-known/openid-configuration`, runs PKCE S256 with a loopback callback (`scope: openid profile email offline_access resource.invoke chatgpt.tokens.use.direct`), verifies the ID token, and auto-refreshes tokens before expiry.
- **ACP Agent**: Command is whitespace-split into program + arguments (no shell evaluation, so paths with spaces are unsupported). Registration probes readiness briefly before saving.
- **Custom CLI**: If `{{system_prompt}}` is omitted from `args`, discovered instructions are prepended to `{{prompt}}`. Each argument is passed verbatim without shell interpretation.

---

## 3. Live Usage & Reset Tickets (`reset_credits.rs`)

Redemptions are serialized per account by `ResetCreditCoordinator`, which retains pending idempotency keys across transient/unconfirmed errors and clears them on concrete outcomes (`Reset`, `NothingToReset`, `AlreadyRedeemed`, `NoCredit`) or settled failures (`SignedOut`, `RateLimited`, `CoolingDown`, `MalformedCredit`).

### Claude CLI (`cedar_ember`)
- **Credentials**: Reads `claudeAiOauth.accessToken` from `${CLAUDE_CONFIG_DIR:-~/.claude}/.credentials.json` and `oauthAccount.organizationUuid` from `.claude.json`.
- **Endpoints**:
  - Usage & grants: `GET https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1`
  - Redemption: `POST https://api.anthropic.com/api/organizations/{org}/reset_rate_limits`
- **Ticket grouping**: Active, unexpired grants are grouped into `5-hour reset`, `Weekly reset`, `Fable reset`, and `Full reset`.
- **Limitation**: macOS Keychain-backed Claude logins are not file-readable and report unavailable.

### Codex CLI & ChatGPT OAuth (`wham`)
- **Credentials**: `CodexCli` reads `${CODEX_HOME:-~/.codex}/auth.json` (`tokens.access_token`, optional `tokens.account_id`); `ChatGptOAuth` uses its token in `CredentialStore`.
- **Endpoints**:
  - Usage: `GET https://chatgpt.com/backend-api/wham/usage`
  - Credits: `GET https://chatgpt.com/backend-api/wham/rate-limit-reset-credits` (best-effort; windows still render if unavailable)
  - Redemption: `POST https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume` (deterministic SHA-256 UUID `redeem_request_id`)

> **Caveat**: Both Claude (`cedar_ember`) and ChatGPT (`wham`) endpoints are unofficial/undocumented and may change upstream. For providers without API-based redemption, use `meh usage --record-ticket` or `/usage record-ticket` to record external resets locally.

---

## 4. Startup Diff & Live Recovery Detection

1. **Startup diff**: On launch (and `meh providers` / `meh usage`), `meh` loads `~/.meh/runtime/last_session_providers.json`, restores prior inference 429 limits (so a successful `/models` list never falsely marks inference as recovered), probes enabled providers, and classifies each into `Ready`, `RecoveredSinceLastSession`, `StillRateLimited`, `NewlyRateLimited`, or `NeedsAttention`.
2. **Mid-session watcher (`ResetDetector`)**:
   - `RateLimited -> Ready` past ETA logs `Scheduled5h` / `Scheduled1w` / `Scheduled1m`.
   - Early or unexpected recovery logs `SpecialDetected`, triggers a TUI **"Reset Occurred!"** toast, and auto-resumes paused `/goal` runs when enabled.
   - Manual ticket redemption or external recording logs `ManualTicket` and clears tracked rate limits on successful redemption.
