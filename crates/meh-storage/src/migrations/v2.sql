CREATE TABLE IF NOT EXISTS provider_status_snapshots (
    provider_id TEXT PRIMARY KEY,
    status_json TEXT NOT NULL,
    captured_at INTEGER NOT NULL
);

-- Accept data written against the original schema using the core enum's serde names.
UPDATE reset_events
SET kind = CASE kind
    WHEN 'scheduled5h' THEN 'scheduled_5h'
    WHEN 'scheduled1w' THEN 'scheduled_1w'
    WHEN 'scheduled1m' THEN 'scheduled_1m'
END
WHERE kind IN ('scheduled5h', 'scheduled1w', 'scheduled1m');

CREATE INDEX IF NOT EXISTS sessions_by_start ON sessions (started_at DESC, id);
CREATE INDEX IF NOT EXISTS token_usage_by_session ON token_usage_events (session_id);
CREATE INDEX IF NOT EXISTS reset_events_by_time ON reset_events (occurred_at DESC);
