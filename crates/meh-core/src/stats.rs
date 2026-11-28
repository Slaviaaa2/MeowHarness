use serde::{Deserialize, Serialize};

/// Token counters for one request or aggregated window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input_tokens
            + self.output_tokens
            + self.cache_read_tokens
            + self.cache_write_tokens
            + self.reasoning_tokens
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
    }
}

/// Aggregated statistics for a single provider in `/history`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStats {
    pub provider_id: String,
    pub requests: u64,
    pub tokens: TokenUsage,
    pub estimated_cost_usd: f64,
    pub plan_covered_requests: u64,
}

/// Summary of one historical `meh` session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub provider_id: String,
    pub model_id: String,
    pub started_at_unix: i64,
    pub tokens: TokenUsage,
}

/// Aggregate `/history` view payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistorySummary {
    pub total_sessions: u64,
    pub total_tokens: TokenUsage,
    pub total_estimated_cost_usd: f64,
    pub by_provider: Vec<ProviderStats>,
    pub recent_sessions: Vec<SessionSummary>,
}
