//! Persistence layer for `/history` token telemetry, session records, `/usage` reset logs, and `/goal` state.

mod migrations;
mod sqlite;

pub use sqlite::{
    DailyUsagePoint, HistoryFilter, ModelStats, ProviderStatusSnapshot, SessionRecord,
    SessionUsageSummary, SqliteHistoryStore, TokenUsageEvent, UsageTotals,
};

use meh_core::{HistorySummary, ResetEvent, ResetEventKind, Result, TokenUsage};
use std::sync::RwLock;

/// Initial SQLite schema (see `docs/ARCHITECTURE.md` section 4).
pub const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    cwd TEXT NOT NULL,
    default_provider TEXT NOT NULL,
    default_model TEXT NOT NULL,
    title TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS token_usage_events (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    estimated_cost_usd REAL NOT NULL,
    covered_by_plan INTEGER NOT NULL,
    recorded_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS reset_events (
    id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    window_label TEXT NOT NULL,
    note TEXT NOT NULL,
    occurred_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS goals (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    objective TEXT NOT NULL,
    spec_json TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

/// Storage trait consumed by TUI views (`/history`, `/usage`) and the orchestrator.
pub trait HistoryStore: Send + Sync {
    fn record_reset_event(&self, event: ResetEvent) -> Result<()>;
    fn list_reset_events(
        &self,
        kind_filter: Option<ResetEventKind>,
        provider_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ResetEvent>>;
    fn record_tokens(&self, provider_id: &str, usage: TokenUsage, cost_usd: f64) -> Result<()>;
    fn history_summary(&self) -> Result<HistorySummary>;
}

/// Thread-safe in-memory store for callers that do not need persistence.
#[derive(Default)]
pub struct InMemoryHistoryStore {
    reset_events: RwLock<Vec<ResetEvent>>,
    summary: RwLock<HistorySummary>,
}

impl HistoryStore for InMemoryHistoryStore {
    fn record_reset_event(&self, event: ResetEvent) -> Result<()> {
        let mut guard = self
            .reset_events
            .write()
            .map_err(|e| meh_core::MehError::Storage(e.to_string()))?;
        guard.push(event);
        Ok(())
    }

    fn list_reset_events(
        &self,
        kind_filter: Option<ResetEventKind>,
        provider_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ResetEvent>> {
        let guard = self
            .reset_events
            .read()
            .map_err(|e| meh_core::MehError::Storage(e.to_string()))?;
        Ok(guard
            .iter()
            .rev()
            .filter(|ev| kind_filter.is_none_or(|k| ev.kind == k))
            .filter(|ev| provider_filter.is_none_or(|p| ev.provider_id == p))
            .take(limit)
            .cloned()
            .collect())
    }

    fn record_tokens(&self, _provider_id: &str, usage: TokenUsage, cost_usd: f64) -> Result<()> {
        let mut guard = self
            .summary
            .write()
            .map_err(|e| meh_core::MehError::Storage(e.to_string()))?;
        guard.total_tokens.add_assign(&usage);
        guard.total_estimated_cost_usd += cost_usd;
        Ok(())
    }

    fn history_summary(&self) -> Result<HistorySummary> {
        let guard = self
            .summary
            .read()
            .map_err(|e| meh_core::MehError::Storage(e.to_string()))?;
        Ok(guard.clone())
    }
}
