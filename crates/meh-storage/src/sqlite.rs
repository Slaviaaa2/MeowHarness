use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use meh_core::{
    GoalState, HistorySummary, MehError, ProviderStats, ProviderStatus, ResetEvent, ResetEventKind,
    Result, SessionSummary, TokenUsage,
};
use rusqlite::{params, types::Type, Connection, OptionalExtension, Row};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

use crate::{migrations, HistoryStore};

#[derive(Debug, Clone, Default)]
pub struct HistoryFilter {
    pub provider_id: Option<String>,
    pub since_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub started_at_unix: i64,
    pub ended_at_unix: Option<i64>,
    pub cwd: String,
    pub default_provider: String,
    pub default_model: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUsageSummary {
    pub session: SessionRecord,
    pub requests: u64,
    pub totals: UsageTotals,
    pub by_model: Vec<ModelStats>,
    pub reset_events: u64,
}

/// Usage and billing details recorded for a single request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenUsageEvent {
    pub session_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub usage: TokenUsage,
    pub estimated_cost_usd: f64,
    pub covered_by_plan: bool,
    pub recorded_at_unix: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    pub requests: u64,
    pub tokens: TokenUsage,
    pub estimated_cost_usd: f64,
    pub plan_covered_requests: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelStats {
    pub provider_id: String,
    pub model_id: String,
    pub usage: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyUsagePoint {
    /// UTC day number, with 0 representing 1970-01-01.
    pub day_since_unix_epoch: i64,
    pub usage: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatusSnapshot {
    pub provider_id: String,
    pub status: ProviderStatus,
    pub captured_at_unix: i64,
}

const TOKEN_TOTALS: &str = "
    COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
    COALESCE(SUM(cache_read_tokens), 0), COALESCE(SUM(cache_write_tokens), 0),
    COALESCE(SUM(reasoning_tokens), 0)
";

/// SQLite-backed history store. Each connection serializes access across callers.
pub struct SqliteHistoryStore {
    connection: Mutex<Connection>,
}

impl SqliteHistoryStore {
    /// Open or create a database file and apply any pending migrations.
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_connection(Connection::open(path).map_err(storage_error)?)
    }

    /// Create an independent, temporary SQLite database.
    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory().map_err(storage_error)?)
    }

    fn from_connection(mut connection: Connection) -> Result<Self> {
        migrations::migrate(&mut connection).map_err(storage_error)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection.lock().map_err(storage_error)
    }

    pub fn create_session(&self, session: &SessionRecord) -> Result<()> {
        self.connection()?
            .execute(
                "INSERT INTO sessions (id, started_at, ended_at, cwd, default_provider,
                                       default_model, title)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    session.id,
                    session.started_at_unix,
                    session.ended_at_unix,
                    session.cwd,
                    session.default_provider,
                    session.default_model,
                    session.title,
                ],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub fn end_session(&self, id: &str, ended_at_unix: i64) -> Result<()> {
        let updated = self
            .connection()?
            .execute(
                "UPDATE sessions SET ended_at = ?2 WHERE id = ?1",
                params![id, ended_at_unix],
            )
            .map_err(storage_error)?;
        if updated == 0 {
            return Err(MehError::Storage(format!("session '{id}' does not exist")));
        }
        Ok(())
    }

    pub fn get_session(&self, id: &str) -> Result<Option<SessionRecord>> {
        self.connection()?
            .query_row(
                "SELECT id, started_at, ended_at, cwd, default_provider, default_model, title
                 FROM sessions WHERE id = ?1",
                [id],
                session_from_row,
            )
            .optional()
            .map_err(storage_error)
    }

    /// Summarize token usage, model breakdown, and reset events for one session.
    ///
    /// Returns `Ok(None)` when the session does not exist.
    pub fn session_usage_summary(&self, session_id: &str) -> Result<Option<SessionUsageSummary>> {
        let connection = self.connection()?;
        let Some(session) = connection
            .query_row(
                "SELECT id, started_at, ended_at, cwd, default_provider, default_model, title
                 FROM sessions WHERE id = ?1",
                [session_id],
                session_from_row,
            )
            .optional()
            .map_err(storage_error)?
        else {
            return Ok(None);
        };

        let totals = connection
            .query_row(
                &format!(
                    "SELECT {TOKEN_TOTALS}, {BILLING_TOTALS}
                     FROM token_usage_events WHERE session_id = ?1"
                ),
                [session_id],
                |row| totals_from_row(row, 0),
            )
            .map_err(storage_error)?;

        let by_model = {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT provider_id, model_id, {TOKEN_TOTALS}, {BILLING_TOTALS}
                     FROM token_usage_events WHERE session_id = ?1
                     GROUP BY provider_id, model_id
                     ORDER BY provider_id, model_id"
                ))
                .map_err(storage_error)?;
            let rows = statement
                .query_map([session_id], |row| {
                    Ok(ModelStats {
                        provider_id: row.get(0)?,
                        model_id: row.get(1)?,
                        usage: totals_from_row(row, 2)?,
                    })
                })
                .map_err(storage_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(storage_error)?
        };

        let window_end = session.ended_at_unix.unwrap_or_else(now_unix);
        let reset_events = connection
            .query_row(
                "SELECT COUNT(*) FROM reset_events
                 WHERE occurred_at >= ?1 AND occurred_at <= ?2",
                params![session.started_at_unix, window_end],
                |row| row.get::<_, u64>(0),
            )
            .map_err(storage_error)?;

        Ok(Some(SessionUsageSummary {
            session,
            requests: totals.requests,
            totals,
            by_model,
            reset_events,
        }))
    }

    pub fn list_sessions(&self, limit: usize, offset: usize) -> Result<Vec<SessionRecord>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, started_at, ended_at, cwd, default_provider, default_model, title
                 FROM sessions ORDER BY started_at DESC, id LIMIT ?1 OFFSET ?2",
            )
            .map_err(storage_error)?;
        let rows = statement
            .query_map(
                params![page_value(limit), page_value(offset)],
                session_from_row,
            )
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }

    pub fn record_token_event(&self, event: &TokenUsageEvent) -> Result<()> {
        if !event.estimated_cost_usd.is_finite() {
            return Err(MehError::Storage("estimated cost must be finite".into()));
        }
        self.connection()?
            .execute(
                "INSERT INTO token_usage_events
                    (id, session_id, provider_id, model_id, input_tokens, output_tokens,
                     cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_cost_usd,
                     covered_by_plan, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    Uuid::new_v4().to_string(),
                    event.session_id,
                    event.provider_id,
                    event.model_id,
                    event.usage.input_tokens,
                    event.usage.output_tokens,
                    event.usage.cache_read_tokens,
                    event.usage.cache_write_tokens,
                    event.usage.reasoning_tokens,
                    event.estimated_cost_usd,
                    event.covered_by_plan,
                    event.recorded_at_unix,
                ],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub fn usage_totals(&self) -> Result<UsageTotals> {
        let connection = self.connection()?;
        query_usage_totals(&connection).map_err(storage_error)
    }

    pub fn usage_by_provider(&self) -> Result<Vec<ProviderStats>> {
        let connection = self.connection()?;
        query_usage_by_provider(&connection).map_err(storage_error)
    }

    pub fn usage_by_model_filtered(&self, filter: &HistoryFilter) -> Result<Vec<ModelStats>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare(&format!("SELECT provider_id, model_id, {TOKEN_TOTALS}, {BILLING_TOTALS} FROM token_usage_events WHERE (?1 IS NULL OR provider_id = ?1) AND (?2 IS NULL OR recorded_at >= ?2) GROUP BY provider_id, model_id ORDER BY provider_id, model_id")).map_err(storage_error)?;
        let rows = statement
            .query_map(params![filter.provider_id, filter.since_unix], |row| {
                Ok(ModelStats {
                    provider_id: row.get(0)?,
                    model_id: row.get(1)?,
                    usage: totals_from_row(row, 2)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }
    pub fn history_summary_filtered(&self, filter: &HistoryFilter) -> Result<HistorySummary> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(storage_error)?;
        let args = params![filter.provider_id, filter.since_unix];
        let usage = tx.query_row(&format!("SELECT {TOKEN_TOTALS}, {BILLING_TOTALS} FROM token_usage_events WHERE (?1 IS NULL OR provider_id = ?1) AND (?2 IS NULL OR recorded_at >= ?2)"), args, |r| totals_from_row(r, 0)).map_err(storage_error)?;
        let count = tx.query_row("SELECT COUNT(*) FROM sessions WHERE (?1 IS NULL OR default_provider = ?1) AND (?2 IS NULL OR started_at >= ?2)", args, |r| r.get(0)).map_err(storage_error)?;
        let by_provider = {
            let mut st = tx.prepare(&format!("SELECT provider_id, {TOKEN_TOTALS}, {BILLING_TOTALS} FROM token_usage_events WHERE (?1 IS NULL OR provider_id = ?1) AND (?2 IS NULL OR recorded_at >= ?2) GROUP BY provider_id ORDER BY provider_id")).map_err(storage_error)?;
            let rows = st
                .query_map(args, |r| {
                    let u = totals_from_row(r, 1)?;
                    Ok(ProviderStats {
                        provider_id: r.get(0)?,
                        requests: u.requests,
                        tokens: u.tokens,
                        estimated_cost_usd: u.estimated_cost_usd,
                        plan_covered_requests: u.plan_covered_requests,
                    })
                })
                .map_err(storage_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(storage_error)?
        };
        let recent_sessions = {
            let mut st = tx.prepare(&format!("WITH recent AS (SELECT id, title, cwd, default_provider, default_model, started_at FROM sessions WHERE (?1 IS NULL OR default_provider = ?1) AND (?2 IS NULL OR started_at >= ?2) ORDER BY started_at DESC, id LIMIT 20) SELECT recent.id, title, cwd, default_provider, default_model, started_at, {TOKEN_TOTALS} FROM recent LEFT JOIN token_usage_events AS event ON event.session_id = recent.id GROUP BY recent.id ORDER BY started_at DESC, recent.id")).map_err(storage_error)?;
            let rows = st
                .query_map(args, |r| {
                    Ok(SessionSummary {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        cwd: r.get(2)?,
                        provider_id: r.get(3)?,
                        model_id: r.get(4)?,
                        started_at_unix: r.get(5)?,
                        tokens: tokens_from_row(r, 6)?,
                    })
                })
                .map_err(storage_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(storage_error)?
        };
        tx.commit().map_err(storage_error)?;
        Ok(HistorySummary {
            total_sessions: count,
            total_tokens: usage.tokens,
            total_estimated_cost_usd: usage.estimated_cost_usd,
            by_provider,
            recent_sessions,
        })
    }

    pub fn usage_by_model(&self) -> Result<Vec<ModelStats>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT provider_id, model_id, {TOKEN_TOTALS}, {BILLING_TOTALS}
                 FROM token_usage_events GROUP BY provider_id, model_id
                 ORDER BY provider_id, model_id"
            ))
            .map_err(storage_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok(ModelStats {
                    provider_id: row.get(0)?,
                    model_id: row.get(1)?,
                    usage: totals_from_row(row, 2)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }

    /// Return days with recorded activity in chronological order, bucketed by UTC.
    pub fn daily_usage(&self) -> Result<Vec<DailyUsagePoint>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(&format!(
                "SELECT recorded_at / 86400 - (recorded_at % 86400 < 0) AS utc_day,
                        {TOKEN_TOTALS}, {BILLING_TOTALS}
                 FROM token_usage_events GROUP BY utc_day ORDER BY utc_day"
            ))
            .map_err(storage_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok(DailyUsagePoint {
                    day_since_unix_epoch: row.get(0)?,
                    usage: totals_from_row(row, 1)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }

    pub fn recent_sessions(&self, limit: usize, offset: usize) -> Result<Vec<SessionSummary>> {
        let connection = self.connection()?;
        query_recent_sessions(&connection, limit, offset).map_err(storage_error)
    }

    pub fn upsert_goal(&self, session_id: &str, goal: &GoalState) -> Result<()> {
        let spec_json = serde_json::to_string(goal).map_err(storage_error)?;
        self.connection()?
            .execute(
                "INSERT INTO goals (id, session_id, objective, spec_json, status, updated_at)
                 VALUES (?1, ?2, ?3, ?4, json_extract(?4, '$.phase'), ?5)
                 ON CONFLICT(id) DO UPDATE SET session_id = excluded.session_id,
                     objective = excluded.objective, spec_json = excluded.spec_json,
                     status = excluded.status, updated_at = excluded.updated_at",
                params![
                    goal.id.to_string(),
                    session_id,
                    goal.objective,
                    spec_json,
                    goal.updated_at_unix,
                ],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub fn get_goal(&self, id: Uuid) -> Result<Option<GoalState>> {
        self.connection()?
            .query_row(
                "SELECT spec_json FROM goals WHERE id = ?1",
                [id.to_string()],
                |row| json_from_row(row, 0),
            )
            .optional()
            .map_err(storage_error)
    }

    /// Return the original session associated with a goal.
    pub fn goal_session_id(&self, id: Uuid) -> Result<Option<String>> {
        self.connection()?
            .query_row(
                "SELECT session_id FROM goals WHERE id = ?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)
    }

    /// List goals by most recent update, using goal IDs to break ties.
    pub fn list_goals(&self) -> Result<Vec<GoalState>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare("SELECT spec_json FROM goals ORDER BY updated_at DESC, id")
            .map_err(storage_error)?;
        let rows = statement
            .query_map([], |row| json_from_row(row, 0))
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }

    /// Keep the latest captured availability status for each provider.
    pub fn upsert_provider_status(
        &self,
        provider_id: &str,
        status: &ProviderStatus,
        captured_at_unix: i64,
    ) -> Result<()> {
        let status_json = serde_json::to_string(status).map_err(storage_error)?;
        self.connection()?
            .execute(
                "INSERT INTO provider_status_snapshots (provider_id, status_json, captured_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(provider_id) DO UPDATE SET status_json = excluded.status_json,
                     captured_at = excluded.captured_at
                 WHERE excluded.captured_at >= provider_status_snapshots.captured_at",
                params![provider_id, status_json, captured_at_unix],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub fn list_provider_statuses(&self) -> Result<Vec<ProviderStatusSnapshot>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT provider_id, status_json, captured_at
                 FROM provider_status_snapshots ORDER BY provider_id",
            )
            .map_err(storage_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok(ProviderStatusSnapshot {
                    provider_id: row.get(0)?,
                    status: json_from_row(row, 1)?,
                    captured_at_unix: row.get(2)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }
}

impl HistoryStore for SqliteHistoryStore {
    fn record_reset_event(&self, event: ResetEvent) -> Result<()> {
        self.connection()?
            .execute(
                "INSERT INTO reset_events (id, provider_id, kind, window_label, note, occurred_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    event.id.to_string(),
                    event.provider_id,
                    reset_kind_name(event.kind),
                    event.window_label,
                    event.note,
                    event.occurred_at_unix,
                ],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    fn list_reset_events(
        &self,
        kind_filter: Option<ResetEventKind>,
        provider_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ResetEvent>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, provider_id, kind, window_label, note, occurred_at FROM reset_events
                 WHERE (?1 IS NULL OR kind = ?1) AND (?2 IS NULL OR provider_id = ?2)
                 ORDER BY occurred_at DESC, rowid DESC LIMIT ?3",
            )
            .map_err(storage_error)?;
        let rows = statement
            .query_map(
                params![
                    kind_filter.map(reset_kind_name),
                    provider_filter,
                    page_value(limit)
                ],
                reset_event_from_row,
            )
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    }

    fn record_tokens(&self, provider_id: &str, usage: TokenUsage, cost_usd: f64) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(storage_error)?;
        // The compatibility API has no session, model, or plan information.
        self.record_token_event(&TokenUsageEvent {
            session_id: String::new(),
            provider_id: provider_id.to_owned(),
            model_id: String::new(),
            usage,
            estimated_cost_usd: cost_usd,
            covered_by_plan: false,
            recorded_at_unix: i64::try_from(now.as_secs()).map_err(storage_error)?,
        })
    }

    fn history_summary(&self) -> Result<HistorySummary> {
        // Keep all parts of the summary on the same read snapshot, including
        // when another process writes to the database.
        let mut connection = self.connection()?;
        let transaction = connection.transaction().map_err(storage_error)?;
        let usage = query_usage_totals(&transaction).map_err(storage_error)?;
        let summary = HistorySummary {
            total_sessions: transaction
                .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
                .map_err(storage_error)?,
            total_tokens: usage.tokens,
            total_estimated_cost_usd: usage.estimated_cost_usd,
            by_provider: query_usage_by_provider(&transaction).map_err(storage_error)?,
            recent_sessions: query_recent_sessions(&transaction, 20, 0).map_err(storage_error)?,
        };
        transaction.commit().map_err(storage_error)?;
        Ok(summary)
    }
}

const BILLING_TOTALS: &str =
    "COUNT(*), COALESCE(SUM(estimated_cost_usd), 0.0), COUNT(CASE WHEN covered_by_plan THEN 1 END)";

fn query_usage_totals(connection: &Connection) -> rusqlite::Result<UsageTotals> {
    connection.query_row(
        &format!("SELECT {TOKEN_TOTALS}, {BILLING_TOTALS} FROM token_usage_events"),
        [],
        |row| totals_from_row(row, 0),
    )
}

fn query_usage_by_provider(connection: &Connection) -> rusqlite::Result<Vec<ProviderStats>> {
    let mut statement = connection.prepare(&format!(
        "SELECT provider_id, {TOKEN_TOTALS}, {BILLING_TOTALS}
         FROM token_usage_events GROUP BY provider_id ORDER BY provider_id"
    ))?;
    let rows = statement.query_map([], |row| {
        let totals = totals_from_row(row, 1)?;
        Ok(ProviderStats {
            provider_id: row.get(0)?,
            requests: totals.requests,
            tokens: totals.tokens,
            estimated_cost_usd: totals.estimated_cost_usd,
            plan_covered_requests: totals.plan_covered_requests,
        })
    })?;
    rows.collect()
}

fn query_recent_sessions(
    connection: &Connection,
    limit: usize,
    offset: usize,
) -> rusqlite::Result<Vec<SessionSummary>> {
    let mut statement = connection.prepare(&format!(
        "WITH recent AS (
             SELECT id, title, cwd, default_provider, default_model, started_at
             FROM sessions ORDER BY started_at DESC, id LIMIT ?1 OFFSET ?2
         )
         SELECT recent.id, title, cwd, default_provider, default_model, started_at, {TOKEN_TOTALS}
         FROM recent LEFT JOIN token_usage_events AS event ON event.session_id = recent.id
         GROUP BY recent.id ORDER BY started_at DESC, recent.id"
    ))?;
    let rows = statement.query_map(params![page_value(limit), page_value(offset)], |row| {
        Ok(SessionSummary {
            id: row.get(0)?,
            title: row.get(1)?,
            cwd: row.get(2)?,
            provider_id: row.get(3)?,
            model_id: row.get(4)?,
            started_at_unix: row.get(5)?,
            tokens: tokens_from_row(row, 6)?,
        })
    })?;
    rows.collect()
}

fn session_from_row(row: &Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: row.get(0)?,
        started_at_unix: row.get(1)?,
        ended_at_unix: row.get(2)?,
        cwd: row.get(3)?,
        default_provider: row.get(4)?,
        default_model: row.get(5)?,
        title: row.get(6)?,
    })
}

fn tokens_from_row(row: &Row<'_>, start: usize) -> rusqlite::Result<TokenUsage> {
    Ok(TokenUsage {
        input_tokens: row.get(start)?,
        output_tokens: row.get(start + 1)?,
        cache_read_tokens: row.get(start + 2)?,
        cache_write_tokens: row.get(start + 3)?,
        reasoning_tokens: row.get(start + 4)?,
    })
}

fn totals_from_row(row: &Row<'_>, start: usize) -> rusqlite::Result<UsageTotals> {
    Ok(UsageTotals {
        tokens: tokens_from_row(row, start)?,
        requests: row.get(start + 5)?,
        estimated_cost_usd: row.get(start + 6)?,
        plan_covered_requests: row.get(start + 7)?,
    })
}

fn reset_kind_name(kind: ResetEventKind) -> &'static str {
    match kind {
        ResetEventKind::ManualTicket => "manual_ticket",
        ResetEventKind::Scheduled5h => "scheduled_5h",
        ResetEventKind::Scheduled1w => "scheduled_1w",
        ResetEventKind::Scheduled1m => "scheduled_1m",
        ResetEventKind::SpecialDetected => "special_detected",
    }
}

fn reset_event_from_row(row: &Row<'_>) -> rusqlite::Result<ResetEvent> {
    let id = Uuid::parse_str(&row.get::<_, String>(0)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
    })?;
    let kind = match row.get::<_, String>(2)?.as_str() {
        "manual_ticket" => ResetEventKind::ManualTicket,
        "scheduled_5h" => ResetEventKind::Scheduled5h,
        "scheduled_1w" => ResetEventKind::Scheduled1w,
        "scheduled_1m" => ResetEventKind::Scheduled1m,
        "special_detected" => ResetEventKind::SpecialDetected,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                2,
                Type::Text,
                "unknown reset event kind".into(),
            ));
        }
    };
    Ok(ResetEvent {
        id,
        provider_id: row.get(1)?,
        kind,
        window_label: row.get(3)?,
        note: row.get(4)?,
        occurred_at_unix: row.get(5)?,
    })
}

fn json_from_row<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    serde_json::from_str(&row.get::<_, String>(column)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
    })
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn page_value(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn storage_error(error: impl std::fmt::Display) -> MehError {
    MehError::Storage(error.to_string())
}

#[cfg(test)]
mod tests;
