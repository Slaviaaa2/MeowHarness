//! Persistent session lifecycle and attribution of usage events.
use meh_core::{Result, TokenUsage};
use meh_storage::{SessionRecord, SqliteHistoryStore, TokenUsageEvent};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub struct SessionHistory {
    store: SqliteHistoryStore,
    id: Uuid,
    finished: bool,
}
impl SessionHistory {
    pub fn start(
        path: &Path,
        cwd: &Path,
        provider: &str,
        model: &str,
        title: &str,
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let store = SqliteHistoryStore::open(path)?;
        let id = Uuid::new_v4();
        store.create_session(&SessionRecord {
            id: id.to_string(),
            started_at_unix: now(),
            ended_at_unix: None,
            cwd: cwd.to_string_lossy().into_owned(),
            default_provider: provider.into(),
            default_model: model.into(),
            title: title.into(),
        })?;
        Ok(Self {
            store,
            id,
            finished: false,
        })
    }
    pub fn id(&self) -> Uuid {
        self.id
    }
    #[cfg(test)]
    pub fn record(&self, provider: &str, model: &str, usage: TokenUsage) -> Result<()> {
        self.record_with_cost(
            provider,
            model,
            usage,
            meh_core::estimate_cost_usd(model, &usage),
            false,
        )
    }
    pub fn record_with_cost(
        &self,
        provider: &str,
        model: &str,
        usage: TokenUsage,
        estimated_cost_usd: f64,
        covered_by_plan: bool,
    ) -> Result<()> {
        self.store.record_token_event(&TokenUsageEvent {
            session_id: self.id.to_string(),
            provider_id: provider.into(),
            model_id: model.into(),
            usage,
            estimated_cost_usd,
            covered_by_plan,
            recorded_at_unix: now(),
        })
    }
    pub fn finish(mut self) -> Result<()> {
        self.store.end_session(&self.id.to_string(), now())?;
        self.finished = true;
        Ok(())
    }
}
impl Drop for SessionHistory {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.store.end_session(&self.id.to_string(), now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_storage::HistoryStore;
    #[test]
    fn persistent_lifecycle_associates_usage_and_closes_on_error_path() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("history.db");
        let id;
        {
            let history = SessionHistory::start(
                &db_path,
                dir.path(),
                "provider",
                "model",
                "Interactive session",
            )
            .unwrap();
            id = history.id().to_string();
            history
                .record(
                    "provider",
                    "model",
                    TokenUsage {
                        input_tokens: 12,
                        output_tokens: 3,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let db = SqliteHistoryStore::open(&db_path).unwrap();
        let session = db.get_session(&id).unwrap().unwrap();
        assert!(session.ended_at_unix.is_some());
        let summary = db.history_summary().unwrap();
        assert_eq!(summary.total_sessions, 1);
        let record = summary.recent_sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!(record.tokens.input_tokens, 12);
        assert_eq!(record.tokens.output_tokens, 3);
    }
}
