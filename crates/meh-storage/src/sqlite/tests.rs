use meh_core::{GoalItem, GoalPhase};

use super::*;

fn session(id: &str, started_at_unix: i64) -> SessionRecord {
    SessionRecord {
        id: id.into(),
        started_at_unix,
        ended_at_unix: None,
        cwd: "/projects/meh".into(),
        default_provider: "claude".into(),
        default_model: "opus".into(),
        title: format!("Session {id}"),
    }
}

#[test]
fn migrations_upgrade_v1_and_are_idempotent() {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(crate::SCHEMA_V1).unwrap();
    connection
        .execute_batch(
            "INSERT INTO sessions VALUES ('old', 10, NULL, '/projects/meh', 'claude', 'opus', 'Old');",
        )
        .unwrap();
    let reset_id = Uuid::new_v4();
    connection
        .execute(
            "INSERT INTO reset_events VALUES (?1, 'claude', 'scheduled5h', '5h', 'Expired', 10)",
            [reset_id.to_string()],
        )
        .unwrap();
    let store = SqliteHistoryStore::from_connection(connection).unwrap();
    {
        let mut connection = store.connection().unwrap();
        migrations::migrate(&mut connection).unwrap();
        let versions: Vec<i64> = connection
            .prepare("SELECT version FROM schema_migrations ORDER BY version")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(versions, [1, 2]);
    }

    assert_eq!(store.get_session("old").unwrap().unwrap().title, "Old");
    assert!(store.list_provider_statuses().unwrap().is_empty());
    let resets = store
        .list_reset_events(Some(ResetEventKind::Scheduled5h), Some("claude"), 2)
        .unwrap();
    assert_eq!(resets.len(), 1);
    assert_eq!(resets[0].id, reset_id);
}

#[test]
fn sessions_create_end_and_paginate() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    assert_eq!(store.get_session("missing").unwrap(), None);
    assert!(store.end_session("missing", 42).is_err());

    let mut first = session("first", 10);
    let second = session("second", 30);
    let third = session("third", 30);
    for record in [&first, &third, &second] {
        store.create_session(record).unwrap();
    }
    assert!(store.create_session(&first).is_err());
    assert_eq!(store.get_session("first").unwrap(), Some(first.clone()));
    store.end_session("first", 42).unwrap();
    first.ended_at_unix = Some(42);
    assert_eq!(store.get_session("first").unwrap(), Some(first.clone()));
    assert_eq!(store.list_sessions(2, 0).unwrap(), vec![second, third]);
    assert_eq!(store.list_sessions(2, 2).unwrap(), vec![first]);
    assert!(store.list_sessions(1, usize::MAX).unwrap().is_empty());
    assert!(store.list_sessions(0, 0).unwrap().is_empty());
    let summaries = store.recent_sessions(1, 1).unwrap();
    assert_eq!(summaries[0].id, "third");
    assert_eq!(summaries[0].tokens, TokenUsage::default());
}

#[test]
fn aggregates_usage_by_provider_model_day_and_session() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    assert_eq!(store.usage_totals().unwrap(), UsageTotals::default());
    assert!(store.usage_by_provider().unwrap().is_empty());
    assert!(store.usage_by_model().unwrap().is_empty());
    assert!(store.daily_usage().unwrap().is_empty());
    assert!(store.history_summary().unwrap().recent_sessions.is_empty());

    store.create_session(&session("first", 0)).unwrap();
    store.create_session(&session("second", 86_400)).unwrap();
    let usage = TokenUsage {
        input_tokens: 10,
        output_tokens: 20,
        cache_read_tokens: 30,
        cache_write_tokens: 40,
        reasoning_tokens: 50,
    };
    for (session_id, provider_id, model_id, cost, covered, recorded_at_unix) in [
        ("first", "claude", "shared", 0.25, true, -1),
        ("first", "claude", "shared", 0.5, false, 0),
        ("first", "claude", "opus", 1.0, true, 86_399),
        ("second", "openai", "shared", 2.0, false, 86_400),
    ] {
        store
            .record_token_event(&TokenUsageEvent {
                session_id: session_id.into(),
                provider_id: provider_id.into(),
                model_id: model_id.into(),
                usage,
                estimated_cost_usd: cost,
                covered_by_plan: covered,
                recorded_at_unix,
            })
            .unwrap();
    }
    let empty = HistoryFilter::default();
    let unfiltered = store.history_summary().unwrap();
    let filtered = store.history_summary_filtered(&empty).unwrap();
    assert_eq!(filtered.total_sessions, unfiltered.total_sessions);
    assert_eq!(filtered.total_tokens, unfiltered.total_tokens);
    assert_eq!(
        store.usage_by_model_filtered(&empty).unwrap(),
        store.usage_by_model().unwrap()
    );
    let provider = HistoryFilter {
        provider_id: Some("openai".into()),
        since_unix: None,
    };
    assert_eq!(
        store
            .history_summary_filtered(&provider)
            .unwrap()
            .by_provider[0]
            .requests,
        1
    );
    assert_eq!(store.usage_by_model_filtered(&provider).unwrap().len(), 1);
    let days = HistoryFilter {
        provider_id: None,
        since_unix: Some(86_400),
    };
    assert_eq!(
        store
            .history_summary_filtered(&days)
            .unwrap()
            .total_sessions,
        1
    );
    assert_eq!(
        store.usage_by_model_filtered(&days).unwrap()[0]
            .usage
            .requests,
        1
    );
    let totals = store.usage_totals().unwrap();
    assert_eq!(
        totals,
        UsageTotals {
            requests: 4,
            tokens: TokenUsage {
                input_tokens: 40,
                output_tokens: 80,
                cache_read_tokens: 120,
                cache_write_tokens: 160,
                reasoning_tokens: 200,
            },
            estimated_cost_usd: 3.75,
            plan_covered_requests: 2,
        }
    );

    let providers = store.usage_by_provider().unwrap();
    assert_eq!(providers.len(), 2);
    let claude = &providers[0];
    assert_eq!(claude.provider_id, "claude");
    assert_eq!(claude.requests, 3);
    assert_eq!(claude.tokens.input_tokens, 30);
    assert_eq!(claude.estimated_cost_usd, 1.75);
    assert_eq!(claude.plan_covered_requests, 2);
    assert_eq!(providers[1].provider_id, "openai");
    assert_eq!(providers[1].tokens, usage);

    let models = store.usage_by_model().unwrap();
    assert_eq!(
        models
            .iter()
            .map(|model| (
                model.provider_id.as_str(),
                model.model_id.as_str(),
                model.usage.requests
            ))
            .collect::<Vec<_>>(),
        [
            ("claude", "opus", 1),
            ("claude", "shared", 2),
            ("openai", "shared", 1)
        ],
    );
    assert_eq!(models[1].usage.estimated_cost_usd, 0.75);
    assert_eq!(models[1].usage.plan_covered_requests, 1);

    let days = store.daily_usage().unwrap();
    assert_eq!(
        days.iter()
            .map(|day| (day.day_since_unix_epoch, day.usage.requests))
            .collect::<Vec<_>>(),
        [(-1, 1), (0, 2), (1, 1)],
    );
    assert_eq!(days[1].usage.tokens.cache_write_tokens, 80);
    assert_eq!(days[1].usage.estimated_cost_usd, 1.5);
    assert_eq!(days[1].usage.plan_covered_requests, 1);

    let summary = store.history_summary().unwrap();
    assert_eq!(summary.total_sessions, 2);
    assert_eq!(summary.total_tokens, totals.tokens);
    assert_eq!(summary.total_estimated_cost_usd, totals.estimated_cost_usd);
    assert_eq!(summary.by_provider[0].requests, claude.requests);
    assert_eq!(summary.recent_sessions[0].id, "second");
    assert_eq!(summary.recent_sessions[0].tokens, usage);
    assert_eq!(summary.recent_sessions[1].id, "first");
    assert_eq!(summary.recent_sessions[1].tokens, claude.tokens);
}

#[test]
fn legacy_record_tokens_contributes_to_history() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    let history: &dyn HistoryStore = &store;
    let usage = TokenUsage {
        output_tokens: 8,
        ..TokenUsage::default()
    };
    history.record_tokens("provider", usage, 0.5).unwrap();
    let summary = history.history_summary().unwrap();
    assert_eq!(summary.total_sessions, 0);
    assert_eq!(summary.total_tokens, usage);
    assert_eq!(summary.total_estimated_cost_usd, 0.5);
    assert_eq!(summary.by_provider[0].provider_id, "provider");
    assert_eq!(summary.by_provider[0].plan_covered_requests, 0);
}

#[test]
fn reset_events_filter_by_all_kinds_and_provider() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    let kinds = [
        ResetEventKind::ManualTicket,
        ResetEventKind::Scheduled5h,
        ResetEventKind::Scheduled1w,
        ResetEventKind::Scheduled1m,
        ResetEventKind::SpecialDetected,
    ];
    let mut claude_events = Vec::new();
    for (index, kind) in kinds.into_iter().enumerate() {
        let timestamp = 10 * index as i64;
        let claude = ResetEvent::new("claude", kind, "quota", "claude reset", timestamp);
        let openai = ResetEvent::new("openai", kind, "quota", "openai reset", timestamp + 1);
        store.record_reset_event(openai.clone()).unwrap();
        store.record_reset_event(claude.clone()).unwrap();
        assert_eq!(
            store.list_reset_events(Some(kind), None, 10).unwrap(),
            vec![openai.clone(), claude.clone()],
        );
        assert_eq!(
            store
                .list_reset_events(Some(kind), Some("openai"), 10)
                .unwrap(),
            vec![openai],
        );
        claude_events.push(claude);
    }
    let newest = store.list_reset_events(None, None, 2).unwrap();
    assert_eq!(newest[0].provider_id, "openai");
    assert_eq!(newest[1], claude_events[4]);
    assert_eq!(
        store.list_reset_events(None, Some("claude"), 3).unwrap(),
        [
            claude_events[4].clone(),
            claude_events[3].clone(),
            claude_events[2].clone(),
        ]
    );
    assert!(store
        .list_reset_events(None, Some("missing"), 10)
        .unwrap()
        .is_empty());
    assert!(store.list_reset_events(None, None, 0).unwrap().is_empty());
}

#[test]
fn goal_upsert_round_trips_updated_state() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    let mut goal = GoalState::new("Implement storage", 10);
    let another_goal = GoalState::new("Review storage", 20);
    assert!(store.get_goal(goal.id).unwrap().is_none());

    store.upsert_goal("first", &goal).unwrap();
    store.upsert_goal("second", &another_goal).unwrap();
    assert_eq!(store.list_goals().unwrap()[0].id, another_goal.id);
    goal.phase = GoalPhase::Verifying;
    goal.items.push(GoalItem {
        title: "Run tests".into(),
        done: true,
    });
    goal.verification_cmd = Some("cargo test -p meh-storage".into());
    goal.active_provider_id = Some("claude".into());
    goal.updated_at_unix = 30;
    store.upsert_goal("first", &goal).unwrap();

    let stored = store.get_goal(goal.id).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(stored).unwrap(),
        serde_json::to_value(&goal).unwrap()
    );
    let goals = store.list_goals().unwrap();
    assert_eq!(
        goals.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [goal.id, another_goal.id]
    );
}

#[test]
fn provider_status_upsert_keeps_latest_capture() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    let limited = ProviderStatus::RateLimited {
        window: "5h".into(),
        remaining_secs: Some(60),
        reset_at_unix: Some(70),
        reason: None,
    };
    store
        .upsert_provider_status("openai", &ProviderStatus::Disabled, 10)
        .unwrap();
    store
        .upsert_provider_status("claude", &limited, 10)
        .unwrap();
    assert_eq!(store.list_provider_statuses().unwrap()[0].status, limited);

    store
        .upsert_provider_status("claude", &ProviderStatus::Ready, 70)
        .unwrap();
    store
        .upsert_provider_status("claude", &limited, 69)
        .unwrap();
    assert_eq!(
        store.list_provider_statuses().unwrap(),
        [
            ProviderStatusSnapshot {
                provider_id: "claude".into(),
                status: ProviderStatus::Ready,
                captured_at_unix: 70,
            },
            ProviderStatusSnapshot {
                provider_id: "openai".into(),
                status: ProviderStatus::Disabled,
                captured_at_unix: 10,
            },
        ]
    );
}

#[test]
fn session_usage_summary_breaks_down_models_and_counts_resets() {
    let store = SqliteHistoryStore::open_in_memory().unwrap();
    assert!(store.session_usage_summary("missing").unwrap().is_none());

    let mut mine = session("mine", 100);
    store.create_session(&mine).unwrap();
    store.create_session(&session("other", 100)).unwrap();
    store.end_session("mine", 500).unwrap();
    mine.ended_at_unix = Some(500);

    let usage = TokenUsage {
        input_tokens: 10,
        output_tokens: 5,
        cache_read_tokens: 2,
        cache_write_tokens: 1,
        reasoning_tokens: 3,
    };
    for (session_id, provider_id, model_id, cost, covered) in [
        ("mine", "openai", "gpt-5", 0.25, false),
        ("mine", "openai", "gpt-5", 0.5, true),
        ("mine", "anthropic", "claude-x", 1.0, true),
        ("other", "openai", "gpt-5", 100.0, false),
    ] {
        store
            .record_token_event(&TokenUsageEvent {
                session_id: session_id.into(),
                provider_id: provider_id.into(),
                model_id: model_id.into(),
                usage,
                estimated_cost_usd: cost,
                covered_by_plan: covered,
                recorded_at_unix: 200,
            })
            .unwrap();
    }
    // Resets inside the session window count; ones outside do not.
    for (occurred_at, provider) in [
        (99, "openai"),
        (100, "openai"),
        (300, "anthropic"),
        (501, "openai"),
    ] {
        store
            .record_reset_event(ResetEvent::new(
                provider,
                ResetEventKind::Scheduled5h,
                "5h",
                "window expired",
                occurred_at,
            ))
            .unwrap();
    }

    let summary = store.session_usage_summary("mine").unwrap().unwrap();
    assert_eq!(summary.session, mine);
    assert_eq!(summary.requests, 3);
    assert_eq!(summary.totals.requests, 3);
    assert_eq!(summary.totals.tokens.input_tokens, 30);
    assert_eq!(summary.totals.tokens.reasoning_tokens, 9);
    assert!((summary.totals.estimated_cost_usd - 1.75).abs() < 1e-9);
    assert_eq!(summary.totals.plan_covered_requests, 2);

    assert_eq!(summary.by_model.len(), 2);
    let anthropic = &summary.by_model[0];
    assert_eq!(anthropic.provider_id, "anthropic");
    assert_eq!(anthropic.model_id, "claude-x");
    assert_eq!(anthropic.usage.requests, 1);
    assert_eq!(anthropic.usage.plan_covered_requests, 1);
    let openai = &summary.by_model[1];
    assert_eq!(openai.provider_id, "openai");
    assert_eq!(openai.model_id, "gpt-5");
    assert_eq!(openai.usage.requests, 2);
    assert_eq!(openai.usage.tokens.input_tokens, 20);
    assert!((openai.usage.estimated_cost_usd - 0.75).abs() < 1e-9);

    // Window is [100, 500]: the events at 100 and 300 count, 99 and 501 do not.
    assert_eq!(summary.reset_events, 2);

    // An open session counts resets up to now.
    store.create_session(&session("open", 100)).unwrap();
    store
        .record_reset_event(ResetEvent::new(
            "openai",
            ResetEventKind::ManualTicket,
            "manual",
            "ticket",
            now_unix() + 3_600,
        ))
        .unwrap();
    let open = store.session_usage_summary("open").unwrap().unwrap();
    assert_eq!(open.requests, 0);
    assert_eq!(open.totals, UsageTotals::default());
    assert!(open.by_model.is_empty());
    // Window is [100, now]: the 100, 300 and 501 resets count; the future one does not.
    assert_eq!(open.reset_events, 3);
}
