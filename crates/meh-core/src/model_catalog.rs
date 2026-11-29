use crate::{ModelInfo, ProviderKind, TokenUsage};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Canonical `provider_id:model_id` model identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider_id: String,
    pub model_id: String,
}

impl ModelRef {
    pub fn new(provider_id: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
        }
    }

    /// Parse a strict `provider_id:model_id` string (splits on the first `:`).
    pub fn parse(raw: &str) -> Option<Self> {
        let (provider, model) = raw.trim().split_once(':')?;
        let provider = provider.trim();
        let model = model.trim();
        if provider.is_empty() || model.is_empty() {
            return None;
        }
        Some(Self {
            provider_id: provider.to_string(),
            model_id: model.to_string(),
        })
    }

    /// Resolve a user-supplied model specification against configured providers.
    ///
    /// If `<prefix>:<rest>` matches a configured provider ID, uses that provider and `<rest>`
    /// (preserving additional colons such as `ollama:llama3:8b`). Otherwise treats the entire
    /// input as a model ID on `active_provider`.
    pub fn resolve(
        raw: &str,
        configured_provider_ids: &[&str],
        active_provider: Option<&str>,
    ) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        if let Some((prefix, rest)) = raw.split_once(':') {
            if configured_provider_ids.contains(&prefix) {
                let model = rest.trim();
                if model.is_empty() {
                    return None;
                }
                return Some(Self::new(prefix, model));
            }
        }
        active_provider.map(|provider| Self::new(provider, raw))
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.provider_id, self.model_id)
    }
}

/// Format a `provider_id:model_id` string.
pub fn format_model_ref(provider_id: &str, model_id: &str) -> String {
    format!("{provider_id}:{model_id}")
}

/// Reference API pricing in USD per 1,000,000 tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_million_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_million_usd: Option<f64>,
}

impl ModelPricing {
    pub const fn new(
        input_per_million_usd: f64,
        output_per_million_usd: f64,
        cache_read_per_million_usd: Option<f64>,
        cache_write_per_million_usd: Option<f64>,
    ) -> Self {
        Self {
            input_per_million_usd,
            output_per_million_usd,
            cache_read_per_million_usd,
            cache_write_per_million_usd,
        }
    }

    /// Compact inline label such as `$3/$15` or `$0.25/$2`.
    pub fn compact_label(&self) -> String {
        format!(
            "{}/{}",
            format_usd_rate(self.input_per_million_usd),
            format_usd_rate(self.output_per_million_usd)
        )
    }

    /// Estimate USD cost for a single token usage record.
    pub fn estimate_cost_usd(&self, usage: &TokenUsage) -> f64 {
        let input = (usage.input_tokens as f64 / 1_000_000.0) * self.input_per_million_usd;
        let output = ((usage.output_tokens + usage.reasoning_tokens) as f64 / 1_000_000.0)
            * self.output_per_million_usd;
        let cache_read = (usage.cache_read_tokens as f64 / 1_000_000.0)
            * self
                .cache_read_per_million_usd
                .unwrap_or(self.input_per_million_usd);
        let cache_write = (usage.cache_write_tokens as f64 / 1_000_000.0)
            * self
                .cache_write_per_million_usd
                .unwrap_or(self.input_per_million_usd);
        input + output + cache_read + cache_write
    }
}

/// Static metadata entry for well-known models.
#[derive(Debug, Clone, Copy)]
pub struct CatalogEntry {
    pub canonical_id: &'static str,
    pub match_prefixes: &'static [&'static str],
    pub display_name: &'static str,
    pub context_window: u32,
    pub supports_tools: bool,
    pub supports_vision: bool,
    pub supports_reasoning: bool,
    pub pricing: ModelPricing,
    pub summary: &'static str,
}

const CATALOG: &[CatalogEntry] = &[
    // Anthropic / Claude (late 2026)
    CatalogEntry {
        canonical_id: "claude-opus-5-5",
        match_prefixes: &["claude-opus-5-5", "claude-opus-5.5"],
        display_name: "Claude Opus 5.5",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(4.0, 20.0, Some(0.20), Some(5.0)),
        summary: "Anthropic flagship reasoning, orchestration & coding model",
    },
    CatalogEntry {
        canonical_id: "claude-sonnet-5-5",
        match_prefixes: &["claude-sonnet-5-5", "claude-sonnet-5.5"],
        display_name: "Claude Sonnet 5.5",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(2.0, 10.0, Some(0.20), Some(2.50)),
        summary: "Balanced everyday coding & agentic Claude 5.5 model",
    },
    CatalogEntry {
        canonical_id: "claude-fable-5-2",
        match_prefixes: &["claude-fable-5-2", "claude-fable-5.2"],
        display_name: "Claude Fable 5.2",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(8.0, 40.0, Some(0.20), Some(10.0)),
        summary: "Anthropic high-depth creative & frontier reasoning model",
    },
    CatalogEntry {
        canonical_id: "claude-haiku-5-5",
        match_prefixes: &["claude-haiku-5-5", "claude-haiku-5.5"],
        display_name: "Claude Haiku 5.5",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.10, 0.50, Some(0.01), Some(0.125)),
        summary: "Ultra-fast, low-cost Claude 5.5 model for quick tasks",
    },
    // Anthropic / Claude (previous generation)
    CatalogEntry {
        canonical_id: "claude-opus-4-6",
        match_prefixes: &["claude-opus-4-6", "claude-opus-4.6"],
        display_name: "Claude Opus 4.6",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(5.0, 25.0, Some(0.50), Some(6.25)),
        summary: "Anthropic flagship reasoning & complex coding model",
    },
    CatalogEntry {
        canonical_id: "claude-sonnet-4-6",
        match_prefixes: &["claude-sonnet-4-6", "claude-sonnet-4.6"],
        display_name: "Claude Sonnet 4.6",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.30), Some(3.75)),
        summary: "Balanced everyday coding & agentic model",
    },
    CatalogEntry {
        canonical_id: "claude-haiku-4-5",
        match_prefixes: &["claude-haiku-4-5", "claude-haiku-4.5"],
        display_name: "Claude Haiku 4.5",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.0, 5.0, Some(0.10), Some(1.25)),
        summary: "Fast, low-cost Claude model for quick tasks",
    },
    CatalogEntry {
        canonical_id: "claude-opus-4-5",
        match_prefixes: &["claude-opus-4-5", "claude-opus-4.5"],
        display_name: "Claude Opus 4.5",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(5.0, 25.0, Some(0.50), Some(6.25)),
        summary: "Previous-gen Anthropic flagship coding model",
    },
    CatalogEntry {
        canonical_id: "claude-sonnet-4-5",
        match_prefixes: &["claude-sonnet-4-5", "claude-sonnet-4.5"],
        display_name: "Claude Sonnet 4.5",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.30), Some(3.75)),
        summary: "High-capability agentic Sonnet 4.5 release",
    },
    CatalogEntry {
        canonical_id: "claude-opus-4-1",
        match_prefixes: &[
            "claude-opus-4-1",
            "claude-opus-4.1",
            "claude-opus-4-0",
            "claude-opus-4-",
        ],
        display_name: "Claude Opus 4.1",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(15.0, 75.0, Some(1.50), Some(18.75)),
        summary: "Claude 4 Opus deep reasoning model",
    },
    CatalogEntry {
        canonical_id: "claude-sonnet-4-0",
        match_prefixes: &["claude-sonnet-4-0", "claude-sonnet-4-"],
        display_name: "Claude Sonnet 4",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.30), Some(3.75)),
        summary: "Claude 4 Sonnet general coding model",
    },
    CatalogEntry {
        canonical_id: "claude-3-7-sonnet",
        match_prefixes: &["claude-3-7-sonnet", "claude-3.7-sonnet"],
        display_name: "Claude 3.7 Sonnet",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.30), Some(3.75)),
        summary: "Hybrid reasoning Sonnet 3.7 model",
    },
    CatalogEntry {
        canonical_id: "claude-3-5-sonnet",
        match_prefixes: &["claude-3-5-sonnet", "claude-3.5-sonnet"],
        display_name: "Claude 3.5 Sonnet",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.30), Some(3.75)),
        summary: "Classic Claude 3.5 Sonnet coding model",
    },
    CatalogEntry {
        canonical_id: "claude-3-5-haiku",
        match_prefixes: &["claude-3-5-haiku", "claude-3.5-haiku"],
        display_name: "Claude 3.5 Haiku",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: false,
        supports_reasoning: false,
        pricing: ModelPricing::new(0.80, 4.0, Some(0.08), Some(1.0)),
        summary: "Fast legacy Haiku model",
    },
    // OpenAI / Codex / ChatGPT (late 2026)
    CatalogEntry {
        canonical_id: "gpt-6.2-astra",
        match_prefixes: &["gpt-6.2-astra"],
        display_name: "GPT-6.2 Astra",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(8.0, 40.0, Some(0.40), None),
        summary: "OpenAI frontier deep-reasoning & architecture model",
    },
    CatalogEntry {
        canonical_id: "gpt-6.2-sol",
        match_prefixes: &["gpt-6.2-sol"],
        display_name: "GPT-6.2 Sol",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(2.0, 10.0, Some(0.10), None),
        summary: "OpenAI flagship everyday coding & agentic model",
    },
    CatalogEntry {
        canonical_id: "gpt-6.1-terra",
        match_prefixes: &["gpt-6.1-terra"],
        display_name: "GPT-6.1 Terra",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.0, 5.0, Some(0.05), None),
        summary: "High-efficiency OpenAI software engineering workhorse",
    },
    CatalogEntry {
        canonical_id: "gpt-6-luna",
        match_prefixes: &["gpt-6-luna"],
        display_name: "GPT-6 Luna",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.10, 0.50, Some(0.01), None),
        summary: "Fast, ultra-low-cost GPT-6 worker model",
    },
    // OpenAI / Codex / ChatGPT (previous generation)
    CatalogEntry {
        canonical_id: "gpt-5.4",
        match_prefixes: &["gpt-5.4"],
        display_name: "GPT-5.4",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(2.50, 15.0, Some(0.25), None),
        summary: "OpenAI flagship reasoning & coding model",
    },
    CatalogEntry {
        canonical_id: "gpt-5.3-codex",
        match_prefixes: &["gpt-5.3-codex"],
        display_name: "GPT-5.3 Codex",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.75, 14.0, Some(0.175), None),
        summary: "Agentic software engineering Codex model",
    },
    CatalogEntry {
        canonical_id: "gpt-5.2-codex",
        match_prefixes: &["gpt-5.2-codex"],
        display_name: "GPT-5.2 Codex",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.75, 14.0, Some(0.175), None),
        summary: "Codex-optimized GPT-5.2 release",
    },
    CatalogEntry {
        canonical_id: "gpt-5.2",
        match_prefixes: &["gpt-5.2"],
        display_name: "GPT-5.2",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.75, 14.0, Some(0.175), None),
        summary: "General-purpose GPT-5.2 reasoning model",
    },
    CatalogEntry {
        canonical_id: "gpt-5.1-codex-mini",
        match_prefixes: &["gpt-5.1-codex-mini", "gpt-5-codex-mini"],
        display_name: "GPT-5.1 Codex Mini",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.25, 2.0, Some(0.025), None),
        summary: "Lightweight, cost-efficient Codex model",
    },
    CatalogEntry {
        canonical_id: "gpt-5.1-codex",
        match_prefixes: &["gpt-5.1-codex", "gpt-5-codex"],
        display_name: "GPT-5.1 Codex",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.25, 10.0, Some(0.125), None),
        summary: "Specialized Codex agentic model",
    },
    CatalogEntry {
        canonical_id: "gpt-5-mini",
        match_prefixes: &["gpt-5-mini"],
        display_name: "GPT-5 Mini",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.25, 2.0, Some(0.025), None),
        summary: "Fast, low-cost GPT-5 family model",
    },
    CatalogEntry {
        canonical_id: "gpt-5-nano",
        match_prefixes: &["gpt-5-nano"],
        display_name: "GPT-5 Nano",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.05, 0.40, Some(0.005), None),
        summary: "Ultra-low-cost high-throughput model",
    },
    CatalogEntry {
        canonical_id: "gpt-5",
        match_prefixes: &["gpt-5.1", "gpt-5"],
        display_name: "GPT-5",
        context_window: 400_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.25, 10.0, Some(0.125), None),
        summary: "Flagship GPT-5 reasoning & tool-calling model",
    },
    CatalogEntry {
        canonical_id: "gpt-4.1-mini",
        match_prefixes: &["gpt-4.1-mini"],
        display_name: "GPT-4.1 Mini",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(0.40, 1.60, Some(0.10), None),
        summary: "1M-context fast coding & instruction model",
    },
    CatalogEntry {
        canonical_id: "gpt-4.1-nano",
        match_prefixes: &["gpt-4.1-nano"],
        display_name: "GPT-4.1 Nano",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(0.10, 0.40, Some(0.025), None),
        summary: "Fastest 1M-context GPT-4.1 tier",
    },
    CatalogEntry {
        canonical_id: "gpt-4.1",
        match_prefixes: &["gpt-4.1"],
        display_name: "GPT-4.1",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(2.0, 8.0, Some(0.50), None),
        summary: "1M-context non-reasoning OpenAI coding model",
    },
    CatalogEntry {
        canonical_id: "gpt-4o-mini",
        match_prefixes: &["gpt-4o-mini"],
        display_name: "GPT-4o Mini",
        context_window: 128_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(0.15, 0.60, Some(0.075), None),
        summary: "Compact multimodal GPT-4o model",
    },
    CatalogEntry {
        canonical_id: "gpt-4o",
        match_prefixes: &["gpt-4o"],
        display_name: "GPT-4o",
        context_window: 128_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(2.50, 10.0, Some(1.25), None),
        summary: "Multimodal omni model",
    },
    CatalogEntry {
        canonical_id: "o3-mini",
        match_prefixes: &["o3-mini"],
        display_name: "OpenAI o3-mini",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: false,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.10, 4.40, Some(0.55), None),
        summary: "Compact STEM & coding reasoning model",
    },
    CatalogEntry {
        canonical_id: "o3",
        match_prefixes: &["o3"],
        display_name: "OpenAI o3",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(2.0, 8.0, Some(0.50), None),
        summary: "Deep multi-step reasoning model",
    },
    CatalogEntry {
        canonical_id: "o4-mini",
        match_prefixes: &["o4-mini"],
        display_name: "OpenAI o4-mini",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.10, 4.40, Some(0.275), None),
        summary: "Fast visual & code reasoning model",
    },
    CatalogEntry {
        canonical_id: "codex-mini-latest",
        match_prefixes: &["codex-mini"],
        display_name: "Codex Mini",
        context_window: 200_000,
        supports_tools: true,
        supports_vision: false,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.50, 6.0, Some(0.375), None),
        summary: "CLI-tuned Codex mini reasoning model",
    },
    // Google Gemini (late 2026)
    CatalogEntry {
        canonical_id: "gemini-4-carbon",
        match_prefixes: &["gemini-4-carbon"],
        display_name: "Gemini 4 Carbon",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(4.0, 20.0, Some(0.20), None),
        summary: "Google frontier reasoning & 1M-context architecture model",
    },
    CatalogEntry {
        canonical_id: "gemini-4-neon",
        match_prefixes: &["gemini-4-neon"],
        display_name: "Gemini 4 Neon",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.15), None),
        summary: "Google flagship multimodal & agentic coding model",
    },
    CatalogEntry {
        canonical_id: "gemini-4-argon",
        match_prefixes: &["gemini-4-argon"],
        display_name: "Gemini 4 Argon",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(2.0, 10.0, Some(0.10), None),
        summary: "Balanced 1M-context Gemini 4 coding model",
    },
    CatalogEntry {
        canonical_id: "gemini-4-hydrogen",
        match_prefixes: &["gemini-4-hydrogen"],
        display_name: "Gemini 4 Hydrogen",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.50, 7.50, Some(0.075), None),
        summary: "Fast, cost-efficient Gemini 4 workhorse model",
    },
    CatalogEntry {
        canonical_id: "gemini-3.8-flash",
        match_prefixes: &["gemini-3.8-flash"],
        display_name: "Gemini 3.8 Flash",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.30, 2.50, Some(0.03), None),
        summary: "Low-latency high-throughput 1M-context Flash model",
    },
    // Google Gemini (previous generation)
    CatalogEntry {
        canonical_id: "gemini-2.5-pro",
        match_prefixes: &["gemini-2.5-pro"],
        display_name: "Gemini 2.5 Pro",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.25, 10.0, Some(0.31), None),
        summary: "Google 1M-context reasoning & coding model",
    },
    CatalogEntry {
        canonical_id: "gemini-2.5-flash-lite",
        match_prefixes: &["gemini-2.5-flash-lite"],
        display_name: "Gemini 2.5 Flash-Lite",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.10, 0.40, Some(0.025), None),
        summary: "Ultra-fast, lowest-cost Gemini 2.5 model",
    },
    CatalogEntry {
        canonical_id: "gemini-2.5-flash",
        match_prefixes: &["gemini-2.5-flash"],
        display_name: "Gemini 2.5 Flash",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.30, 2.50, Some(0.075), None),
        summary: "Fast 1M-context workhorse Gemini model",
    },
    CatalogEntry {
        canonical_id: "gemini-2.0-flash",
        match_prefixes: &["gemini-2.0-flash"],
        display_name: "Gemini 2.0 Flash",
        context_window: 1_000_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: false,
        pricing: ModelPricing::new(0.10, 0.40, Some(0.025), None),
        summary: "Low-latency multimodal Flash model",
    },
    // xAI Grok (late 2026)
    CatalogEntry {
        canonical_id: "grok-4.7",
        match_prefixes: &["grok-4.7"],
        display_name: "Grok 4.7",
        context_window: 500_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(2.0, 6.0, Some(0.50), None),
        summary: "xAI flagship coding & general reasoning model",
    },
    CatalogEntry {
        canonical_id: "grok-420-reasoning",
        match_prefixes: &["grok-420-reasoning", "grok-420"],
        display_name: "Grok 420 Reasoning",
        context_window: 500_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.75), None),
        summary: "xAI deep multi-step reasoning model",
    },
    CatalogEntry {
        canonical_id: "grok-build-0.1",
        match_prefixes: &["grok-build-0.1", "grok-build"],
        display_name: "Grok Build 0.1",
        context_window: 500_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(1.0, 5.0, Some(0.25), None),
        summary: "xAI specialized agentic software engineering model",
    },
    // xAI Grok (previous generation)
    CatalogEntry {
        canonical_id: "grok-4",
        match_prefixes: &["grok-4"],
        display_name: "Grok 4",
        context_window: 256_000,
        supports_tools: true,
        supports_vision: true,
        supports_reasoning: true,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.75), None),
        summary: "xAI flagship reasoning & coding model",
    },
    CatalogEntry {
        canonical_id: "grok-code-fast-1",
        match_prefixes: &["grok-code-fast"],
        display_name: "Grok Code Fast 1",
        context_window: 256_000,
        supports_tools: true,
        supports_vision: false,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.20, 1.50, Some(0.02), None),
        summary: "High-speed agentic coding model by xAI",
    },
    CatalogEntry {
        canonical_id: "grok-3-mini",
        match_prefixes: &["grok-3-mini"],
        display_name: "Grok 3 Mini",
        context_window: 131_072,
        supports_tools: true,
        supports_vision: false,
        supports_reasoning: true,
        pricing: ModelPricing::new(0.30, 0.50, Some(0.075), None),
        summary: "Lightweight xAI reasoning model",
    },
    CatalogEntry {
        canonical_id: "grok-3",
        match_prefixes: &["grok-3"],
        display_name: "Grok 3",
        context_window: 131_072,
        supports_tools: true,
        supports_vision: false,
        supports_reasoning: false,
        pricing: ModelPricing::new(3.0, 15.0, Some(0.75), None),
        summary: "General-purpose Grok 3 model",
    },
];

fn normalize_model_key(model_id: &str) -> String {
    let trimmed = model_id.trim();
    // Strip common gateway prefixes such as `anthropic/`, `openai/`, `google/`, `x-ai/`.
    let stripped = trimmed
        .rsplit_once('/')
        .map(|(_, tail)| tail)
        .unwrap_or(trimmed);
    stripped.to_ascii_lowercase()
}

/// Look up static pricing and capability metadata for a model ID.
pub fn lookup_model(model_id: &str) -> Option<&'static CatalogEntry> {
    let normalized = normalize_model_key(model_id);
    if normalized.is_empty() {
        return None;
    }
    // Prefer exact canonical ID match first, then longest prefix match so `gpt-5-mini` beats `gpt-5`.
    if let Some(exact) = CATALOG
        .iter()
        .find(|entry| entry.canonical_id == normalized)
    {
        return Some(exact);
    }
    CATALOG
        .iter()
        .filter_map(|entry| {
            let best_len = entry
                .match_prefixes
                .iter()
                .filter(|prefix| normalized.starts_with(**prefix))
                .map(|prefix| prefix.len())
                .max()?;
            Some((best_len, entry))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, entry)| entry)
}

/// Construct a `ModelInfo` enriched with known pricing and capabilities when available.
pub fn model_info(model_id: impl Into<String>) -> ModelInfo {
    let id = model_id.into();
    enrich_model_info(ModelInfo {
        id,
        display_name: None,
        context_window: None,
        supports_tools: false,
        supports_vision: false,
        supports_reasoning: false,
        pricing: None,
        summary: None,
    })
}

/// Fill missing metadata fields on a provider-supplied `ModelInfo` from the static catalog.
pub fn enrich_model_info(mut info: ModelInfo) -> ModelInfo {
    if let Some(entry) = lookup_model(&info.id) {
        if info.display_name.is_none() {
            info.display_name = Some(entry.display_name.to_string());
        }
        if info.context_window.is_none() {
            info.context_window = Some(entry.context_window);
        }
        info.supports_tools |= entry.supports_tools;
        info.supports_vision |= entry.supports_vision;
        info.supports_reasoning |= entry.supports_reasoning;
        if info.pricing.is_none() {
            info.pricing = Some(entry.pricing);
        }
        if info.summary.is_none() {
            info.summary = Some(entry.summary.to_string());
        }
    }
    info
}

/// Well-known default models offered for a provider kind when discovery is unavailable or static.
pub fn default_models_for_kind(kind: ProviderKind) -> Vec<ModelInfo> {
    let ids: &[&str] = match kind {
        ProviderKind::ClaudeCli | ProviderKind::AnthropicCompat => &[
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
        ],
        ProviderKind::CodexCli | ProviderKind::ChatGptOAuth => &[
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6.2-astra",
            "gpt-6-luna",
        ],
        ProviderKind::OpenCodeCli => &[
            "opencode/big-pickle",
            "opencode/deepseek-v4.1-flash-free",
            "opencode/beam-free",
            "opencode/flint-40b-free",
            "opencode/mimo-v2.6-flash-free",
        ],
        ProviderKind::OpenAiCompat => &[
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6.2-astra",
            "gpt-6-luna",
        ],
        ProviderKind::Gemini => &[
            "gemini-4-neon",
            "gemini-4-carbon",
            "gemini-4-argon",
            "gemini-4-hydrogen",
            "gemini-3.8-flash",
        ],
        ProviderKind::Grok => &["grok-4.7", "grok-build-0.1", "grok-420-reasoning"],
        ProviderKind::AcpAgent | ProviderKind::CustomCli => &[],
    };
    ids.iter().map(|id| model_info(*id)).collect()
}

/// Estimate USD cost using known reference API pricing (returns `0.0` for unknown models).
pub fn estimate_cost_usd(model_id: &str, usage: &TokenUsage) -> f64 {
    lookup_model(model_id)
        .map(|entry| entry.pricing.estimate_cost_usd(usage))
        .unwrap_or(0.0)
}

/// Whether a provider kind is billed primarily via a subscription plan rather than direct API usage.
pub fn is_plan_covered_kind(kind: ProviderKind) -> bool {
    matches!(
        kind,
        ProviderKind::ClaudeCli | ProviderKind::CodexCli | ProviderKind::ChatGptOAuth
    )
}

/// Format a USD per 1M token rate cleanly (e.g. `$3`, `$0.25`, `$1.25`).
pub fn format_usd_rate(rate: f64) -> String {
    if (rate - rate.round()).abs() < 1e-6 {
        format!("${:.0}", rate.round())
    } else if ((rate * 100.0) - (rate * 100.0).round()).abs() < 1e-6 {
        let s = format!("{rate:.2}");
        format!("${}", s.trim_end_matches('0').trim_end_matches('.'))
    } else {
        let s = format!("{rate:.3}");
        format!("${}", s.trim_end_matches('0').trim_end_matches('.'))
    }
}

/// Format context window size cleanly (e.g. `200K`, `1M`, `128K`).
pub fn format_context_window(tokens: u32) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{}K", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ref_parses_and_resolves_with_colons() {
        let parsed = ModelRef::parse("ollama:llama3:8b").unwrap();
        assert_eq!(parsed.provider_id, "ollama");
        assert_eq!(parsed.model_id, "llama3:8b");
        assert_eq!(parsed.to_string(), "ollama:llama3:8b");
        assert!(ModelRef::parse("bare").is_none());
        assert!(ModelRef::parse("provider:").is_none());

        let providers = ["local", "other"];
        assert_eq!(
            ModelRef::resolve("other:gpt-5", &providers, Some("local")),
            Some(ModelRef::new("other", "gpt-5"))
        );
        assert_eq!(
            ModelRef::resolve("llama3:8b", &providers, Some("local")),
            Some(ModelRef::new("local", "llama3:8b"))
        );
        assert_eq!(ModelRef::resolve("other:", &providers, Some("local")), None);
    }

    #[test]
    fn catalog_enriches_known_models_and_estimates_cost() {
        let sonnet = model_info("claude-sonnet-4-6-20260201");
        assert_eq!(sonnet.display_name.as_deref(), Some("Claude Sonnet 4.6"));
        assert_eq!(sonnet.context_window, Some(200_000));
        assert!(sonnet.supports_tools && sonnet.supports_reasoning);
        assert_eq!(
            sonnet.pricing.unwrap().compact_label(),
            "$3/$15".to_string()
        );

        let mini = model_info("openai/gpt-5-mini");
        assert_eq!(mini.display_name.as_deref(), Some("GPT-5 Mini"));
        assert_eq!(mini.pricing.unwrap().compact_label(), "$0.25/$2");

        let cost = estimate_cost_usd(
            "claude-sonnet-4-6",
            &TokenUsage {
                input_tokens: 1_000_000,
                output_tokens: 1_000_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
            },
        );
        assert!((cost - 18.0).abs() < 1e-6);

        let unknown = model_info("my-local-model");
        assert!(unknown.pricing.is_none());
        assert_eq!(
            estimate_cost_usd("my-local-model", &TokenUsage::default()),
            0.0
        );
    }

    #[test]
    fn default_models_and_pricing_reflect_late_2026_models() {
        let claude = default_models_for_kind(ProviderKind::AnthropicCompat);
        assert_eq!(claude[0].id, "claude-opus-5-5");
        assert_eq!(claude[0].pricing.unwrap().compact_label(), "$4/$20");
        assert_eq!(claude[0].context_window, Some(1_000_000));

        let openai = default_models_for_kind(ProviderKind::OpenAiCompat);
        assert_eq!(openai[0].id, "gpt-6.2-sol");
        assert_eq!(openai[0].pricing.unwrap().compact_label(), "$2/$10");

        let gemini = default_models_for_kind(ProviderKind::Gemini);
        assert_eq!(gemini[0].id, "gemini-4-neon");
        assert_eq!(gemini[0].pricing.unwrap().compact_label(), "$3/$15");

        let grok = default_models_for_kind(ProviderKind::Grok);
        assert_eq!(grok[0].id, "grok-4.7");
        assert_eq!(grok[0].pricing.unwrap().compact_label(), "$2/$6");
    }
}
