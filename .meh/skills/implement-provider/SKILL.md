---
name: implement-provider
description: Step-by-step guide for implementing a new ProviderAdapter and UsageTracker in Meow Harness (`crates/meh-providers`).
---

# Skill: Implementing a Provider Adapter

Use this skill when adding or extending a provider integration in `crates/meh-providers`.

## Checklist
1. **Check `meh-core::provider`**:
   - Ensure `ProviderKind` covers the provider type (`OpenAiCompat`, `AnthropicCompat`, `ClaudeCli`, `ChatGptOAuth`, `CodexCli`, `Grok`, `Gemini`, `AcpAgent`, `CustomCli`).
   - Confirm `AuthMethod` matches (`ApiKey`, `OAuthPkce`, `DeviceCode`, `CliSession`, `None`).
2. **Implement `ProviderAdapter`**:
   - `id(&self) -> &str` and `kind(&self) -> ProviderKind`
   - `health_check(&self) -> Result<ProviderStatus>`
   - `list_models(&self) -> Result<Vec<ModelInfo>>` (discover via `/v1/models` or static/CLI fallback)
   - `complete(&self, req: CompletionRequest) -> Result<CompletionResponse>` (streaming via channel/stream + token accounting)
3. **Implement `UsageTracker`** (if provider exposes limits/quotas):
   - Fetch 5h / 1w / 1m / RPM / TPM / cooldown windows via API headers, usage endpoint, or CLI status output.
   - Populate `reset_tickets` if the provider supports manual/banked/promo resets.
   - Never fabricate usage numbers; mark unsupported fields `None` / `QuotaSource::Unknown`.
4. **Integrate with `ResetDetector`**:
   - Feed every `UsageSnapshot` through `ResetDetector::observe(...)`.
   - When a previously `RateLimited` provider becomes `Ready` ahead of schedule, emit `ResetEventKind::SpecialDetected`.
5. **Wire `/login` Onboarding**:
   - Add an entry to the `/login` wizard spec so users can configure the provider interactively with minimal prompts.
6. **Tests**:
   - Add mock HTTP/CLI unit tests covering: auth header construction, model listing, streaming/non-streaming response parsing, rate-limit `429` / header parsing, and reset recovery detection.
