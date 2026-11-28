//! Non-interactive CLI reports and print mode (`meh -p`, `meh usage`, `meh history`, ...).
//!
//! Child module of `runtime` so it can reuse private helpers via `super::`.
use super::{store, Adapter, ConversationRunner};
use meh_config::AppConfig;
use meh_storage::HistoryStore;

pub fn validate_config(cwd: &std::path::Path) -> anyhow::Result<()> {
    let config = AppConfig::load_merged(Some(cwd))?;
    let issues = config.validate();
    let mut error_count = 0usize;
    for issue in &issues {
        let prefix = if issue.is_error() {
            error_count += 1;
            "ERROR"
        } else {
            "WARN"
        };
        println!("[{prefix}] {}", issue.message);
    }
    if error_count > 0 {
        anyhow::bail!("Configuration has {error_count} validation error(s)");
    }
    println!(
        "Configuration is valid ({} providers, permissions: {}, watch: {}s, auto-reload: {}).",
        config.providers.len(),
        config.effective_permissions().display_badge(),
        config.general.config_watch_interval_secs,
        config.general.auto_reload_config
    );
    Ok(())
}

pub fn print_completion(
    config: &AppConfig,
    provider: Option<&str>,
    model: Option<&str>,
    prompt: &str,
    json: bool,
) -> anyhow::Result<()> {
    let (resolved_provider, resolved_model): (String, Option<String>) = match (provider, model) {
        (None, Some(spec)) => {
            let ids: Vec<&str> = config.providers.iter().map(|p| p.id.as_str()).collect();
            if let Some(mref) =
                meh_core::ModelRef::resolve(spec, &ids, config.general.default_provider.as_deref())
            {
                (mref.provider_id, Some(mref.model_id))
            } else {
                anyhow::bail!("No provider selected");
            }
        }
        (Some(p), m) => (p.to_string(), m.map(str::to_string)),
        (None, None) => {
            if let Some(active) = config.active_model_ref() {
                (active.provider_id, Some(active.model_id))
            } else if let Some(p) = config.general.default_provider.as_deref() {
                (p.to_string(), None)
            } else {
                anyhow::bail!("No provider selected");
            }
        }
    };
    let id = resolved_provider.as_str();
    let cfg = config
        .providers
        .iter()
        .find(|p| p.id == id && p.enabled)
        .ok_or_else(|| anyhow::anyhow!("Provider {id} is not enabled"))?;
    let model = resolved_model
        .as_deref()
        .or(cfg.default_model.as_deref())
        .ok_or_else(|| anyhow::anyhow!("No model selected"))?;
    let cwd = std::env::current_dir()?;
    let history = crate::session_history::SessionHistory::start(
        &meh_config::global_meh_dir().join("history.db"),
        &cwd,
        id,
        model,
        "Print session",
    )?;
    let adapter = Adapter::new(cfg.clone())?;
    let mut conversation = ConversationRunner::new(config, &cwd)?;
    let response = conversation.complete(adapter.adapter(), model, prompt, None)?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "provider": id,
                "model": model,
                "model_ref": meh_core::format_model_ref(id, model),
                "text": response.text,
                "usage": response.usage
            })
        );
    } else {
        println!("{}", response.text);
    }
    history.record_with_cost(
        id,
        model,
        response.usage,
        meh_core::estimate_cost_usd(model, &response.usage),
        meh_core::is_plan_covered_kind(cfg.kind),
    )?;
    history.finish()?;
    Ok(())
}
pub fn show_history(provider: Option<&str>, days: Option<u32>) -> anyhow::Result<()> {
    let db = store(&meh_config::global_meh_dir().join("history.db"))?;
    let filter = meh_storage::HistoryFilter {
        provider_id: provider.map(str::to_owned),
        since_unix: days.map(|d| super::now().saturating_sub(i64::from(d) * 86400)),
    };
    println!(
        "History filters: provider={} days={}",
        provider.unwrap_or("all"),
        days.map(|d| d.to_string()).unwrap_or_else(|| "all".into())
    );
    let history = db.history_summary_filtered(&filter)?;
    println!("Sessions: {} | Input: {} | Output: {} | Cache read: {} | Cache write: {} | Reasoning: {} | Estimated cost: ${:.4}", history.total_sessions, history.total_tokens.input_tokens, history.total_tokens.output_tokens, history.total_tokens.cache_read_tokens, history.total_tokens.cache_write_tokens, history.total_tokens.reasoning_tokens, history.total_estimated_cost_usd);
    println!("\nBy provider:");
    if history.by_provider.is_empty() {
        println!("  (no token usage recorded)");
    }
    for provider in &history.by_provider {
        println!(
            "  {}: {} requests, {} tokens",
            provider.provider_id,
            provider.requests,
            provider.tokens.total()
        );
    }
    println!("\nBy model:");
    let models = db.usage_by_model_filtered(&filter)?;
    if models.is_empty() {
        println!("  (no token usage recorded)");
    }
    for model in models {
        println!(
            "  {}/{}: {} requests, {} tokens",
            model.provider_id,
            model.model_id,
            model.usage.requests,
            model.usage.tokens.total()
        );
    }
    println!("\nRecent sessions:");
    if history.recent_sessions.is_empty() {
        println!("  (none)");
    }
    for session in &history.recent_sessions {
        println!(
            "  {}: {} ({}/{})",
            session.id, session.title, session.provider_id, session.model_id
        );
    }
    Ok(())
}
struct ProbeReport {
    readings: Vec<meh_providers::usage_service::ProviderReading>,
    statuses: std::collections::HashMap<String, meh_core::ProviderStatus>,
    startup: std::collections::HashMap<String, meh_core::StartupProviderState>,
    adapters: Vec<Adapter>,
}
fn probe(config: &AppConfig, only: Option<&str>) -> anyhow::Result<ProbeReport> {
    if let Some(id) = only {
        if !config.providers.iter().any(|p| p.id == id) {
            anyhow::bail!("provider {id} is not configured");
        }
    }
    let db = store(&meh_config::global_meh_dir().join("history.db"))?;
    let path = meh_config::startup::LastSessionSnapshot::default_path();
    let previous = meh_config::startup::LastSessionSnapshot::load(&path)?;
    let mut adapters = Vec::new();
    let mut statuses = std::collections::HashMap::new();
    for cfg in config
        .providers
        .iter()
        .filter(|p| p.enabled && only.is_none_or(|id| id == p.id))
    {
        match Adapter::new(cfg.clone()) {
            Ok(adapter) => adapters.push(adapter),
            Err(e) => {
                statuses.insert(
                    cfg.id.clone(),
                    meh_core::ProviderStatus::Offline {
                        reason: e.to_string(),
                    },
                );
            }
        }
    }
    let refs = adapters
        .iter()
        .map(|a| super::Provider {
            adapter: a.adapter(),
            tracker: a.tracker(),
        })
        .collect();
    let sink = super::Sink(&db);
    let mut service = super::UsageService::new(refs, &sink);
    service.restore_inference_limits(&previous);
    let now = super::now();
    let readings = service.poll(now)?;
    let startup = service.startup_report_for_readings(&previous, &readings, now)?;
    for r in &readings {
        statuses.insert(r.provider_id.clone(), r.status.clone());
    }
    for (id, status) in &statuses {
        db.upsert_provider_status(id, status, now)?;
    }
    let mut saved = if only.is_some() {
        previous.statuses.clone()
    } else {
        Default::default()
    };
    saved.extend(statuses.clone());
    meh_config::startup::LastSessionSnapshot {
        captured_at_unix: now,
        statuses: service.snapshot_statuses(saved, now),
    }
    .save(&path)?;
    drop(service);
    Ok(ProbeReport {
        readings,
        statuses,
        startup,
        adapters,
    })
}
/// Formats a countdown such as `2h 13m`, `3d 4h` or `<1m`.
fn format_duration(secs: u64) -> String {
    match secs {
        0..=59 => "<1m".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d {}h", secs / 86_400, secs % 86_400 / 3600),
    }
}

/// Seconds until `reset_at_unix`, falling back to a provider-reported remaining value.
fn remaining(reset_at_unix: Option<i64>, remaining_secs: Option<u64>, now: i64) -> Option<u64> {
    reset_at_unix
        .map(|t| t.saturating_sub(now).max(0) as u64)
        .or(remaining_secs)
}

/// Human-readable live status. Only reports what the provider returned.
pub(super) fn status_label(status: &meh_core::ProviderStatus, now: i64) -> String {
    use meh_core::ProviderStatus;
    match status {
        ProviderStatus::Ready => "ready".into(),
        ProviderStatus::RateLimited {
            window,
            remaining_secs,
            reset_at_unix,
            reason,
        } => {
            let mut text = format!("rate limited ({window})");
            if let Some(secs) = remaining(*reset_at_unix, *remaining_secs, now) {
                text.push_str(&format!(", resets in {}", format_duration(secs)));
            }
            if let Some(reason) = reason {
                text.push_str(&format!(" — {reason}"));
            }
            text
        }
        ProviderStatus::AuthExpired { reason } => format!("auth expired — {reason}"),
        ProviderStatus::Offline { reason } => format!("offline — {reason}"),
        ProviderStatus::Disabled => "disabled".into(),
    }
}

/// Human-readable startup comparison against the previous session snapshot.
fn startup_label(state: Option<&meh_core::StartupProviderState>) -> String {
    use meh_core::StartupProviderState as S;
    match state {
        None => "not compared".into(),
        Some(S::Ready) => "Ready".into(),
        Some(S::RecoveredSinceLastSession { previous_window }) => {
            format!("RecoveredSinceLastSession (was limited: {previous_window})")
        }
        Some(S::StillRateLimited {
            window,
            remaining_secs,
            has_reset_ticket,
        }) => format!(
            "StillRateLimited ({window}{}{})",
            remaining_secs
                .map(|s| format!(", {} left", format_duration(s)))
                .unwrap_or_default(),
            if *has_reset_ticket {
                ", reset ticket available"
            } else {
                ""
            }
        ),
        Some(S::NewlyRateLimited {
            window,
            remaining_secs,
        }) => format!(
            "NewlyRateLimited ({window}{})",
            remaining_secs
                .map(|s| format!(", {} left", format_duration(s)))
                .unwrap_or_default()
        ),
        Some(S::NeedsAttention(reason)) => format!("NeedsAttention — {reason}"),
    }
}

/// One provider block of the `meh usage` live report.
fn format_usage_entry(
    id: &str,
    status: &meh_core::ProviderStatus,
    startup: Option<&meh_core::StartupProviderState>,
    usage: Option<&meh_core::UsageSnapshot>,
    usage_error: Option<&str>,
    now: i64,
) -> String {
    let mut out = format!(
        "{id}\n  status:  {}\n  startup: {}\n",
        status_label(status, now),
        startup_label(startup)
    );
    match usage {
        Some(usage) if !usage.windows.is_empty() || !usage.reset_tickets.is_empty() => {
            for w in &usage.windows {
                let reset = remaining(w.reset_at_unix, w.remaining_secs, now)
                    .map(|s| format!("resets in {}", format_duration(s)))
                    .unwrap_or_else(|| "reset time unknown".into());
                out.push_str(&format!(
                    "  {} [{}]: {:.1}% used, {reset}\n",
                    w.label,
                    w.kind.label(),
                    w.used_percent
                ));
            }
            let eligible: Vec<_> = usage
                .reset_tickets
                .iter()
                .filter(|t| t.eligible && t.remaining_count != Some(0))
                .collect();
            if eligible.is_empty() {
                out.push_str("  reset tickets: none eligible\n");
            }
            for t in eligible {
                out.push_str(&format!(
                    "  reset ticket: {} ({}){}\n",
                    t.label,
                    t.remaining_count
                        .map(|n| format!("{n} left"))
                        .unwrap_or_else(|| "count unknown".into()),
                    t.note
                        .as_deref()
                        .map(|n| format!(" — {n}"))
                        .unwrap_or_default()
                ));
            }
            if let Some(note) = &usage.source_note {
                out.push_str(&format!("  source: {note}\n"));
            }
        }
        _ => {
            out.push_str("  no live quota data (provider exposes no quota headers/endpoint)\n");
        }
    }
    if let Some(error) = usage_error {
        out.push_str(&format!("  usage error: {error}\n"));
    }
    out
}

pub fn show_usage(config: &AppConfig, logs: bool, provider: Option<&str>) -> anyhow::Result<()> {
    if logs {
        let db = store(&meh_config::global_meh_dir().join("history.db"))?;
        let events = db.list_reset_events(None, provider, 500)?;
        if events.is_empty() {
            println!("No reset events recorded.");
        }
        for e in events {
            println!(
                "{} | {} | {} | {} | {}",
                e.occurred_at_unix,
                e.provider_id,
                e.kind.label(),
                e.window_label,
                e.note
            );
        }
        return Ok(());
    }
    let report = probe(config, provider)?;
    if report.statuses.is_empty() {
        println!("No enabled providers to probe. Run `meh login` or `/login` in TUI.");
        return Ok(());
    }
    let now = super::now();
    let mut ids: Vec<_> = report.statuses.keys().cloned().collect();
    ids.sort();
    for id in ids {
        let reading = report.readings.iter().find(|r| r.provider_id == id);
        print!(
            "{}",
            format_usage_entry(
                &id,
                &report.statuses[&id],
                report.startup.get(&id),
                reading.and_then(|r| r.usage.as_ref()),
                reading.and_then(|r| r.usage_error.as_deref()),
                now,
            )
        );
    }
    Ok(())
}

pub fn use_reset_ticket(
    config: &AppConfig,
    provider_id: &str,
    ticket_id: &str,
) -> anyhow::Result<()> {
    let cfg = config
        .providers
        .iter()
        .find(|p| p.id == provider_id && p.enabled)
        .ok_or_else(|| anyhow::anyhow!("provider {provider_id} is not configured and enabled"))?;
    let db = store(&meh_config::global_meh_dir().join("history.db"))?;
    let adapter = Adapter::new(cfg.clone())?;
    let sink = super::Sink(&db);
    let mut service = super::UsageService::new(
        vec![super::Provider {
            adapter: adapter.adapter(),
            tracker: adapter.tracker(),
        }],
        &sink,
    );
    print!(
        "{}",
        redeem_reset_ticket(&mut service, provider_id, ticket_id, super::now())?
    );
    Ok(())
}

/// Redeem a confirmed ticket (records `ManualTicket` via the service sink) and render the result.
fn redeem_reset_ticket(
    service: &mut super::UsageService<'_>,
    provider_id: &str,
    ticket_id: &str,
    now: i64,
) -> anyhow::Result<String> {
    let confirmation = service.prepare_reset(provider_id, ticket_id)?;
    let usage = service.execute_reset(&confirmation, now)?;
    Ok(format!(
        "Redeemed reset ticket: {}\n{}",
        confirmation.label,
        format_usage_entry(
            provider_id,
            &meh_core::ProviderStatus::Ready,
            None,
            Some(&usage),
            None,
            now,
        )
    ))
}

/// Structured row for `meh providers` (text and `--json`). Never contains secrets.
#[derive(Debug, serde::Serialize)]
struct ProviderRow {
    id: String,
    display_name: String,
    kind: &'static str,
    enabled: bool,
    default_model: Option<String>,
    status: String,
    startup_state: String,
    models: Vec<String>,
    error: Option<String>,
}

fn format_provider_rows(rows: &[ProviderRow]) -> String {
    if rows.is_empty() {
        return "No providers configured yet. Run `meh login` or `/login` in TUI.".into();
    }
    rows.iter()
        .map(|r| {
            let mut text = format!(
                "- {} ({}) [{}]{}\n  model:   {}\n  status:  {}\n  startup: {}\n",
                r.id,
                r.display_name,
                r.kind,
                if r.enabled { "" } else { " (disabled)" },
                r.default_model.as_deref().unwrap_or("-"),
                r.status,
                r.startup_state
            );
            if !r.models.is_empty() {
                text.push_str(&format!("  models:  {}\n", r.models.join(", ")));
            }
            if let Some(error) = &r.error {
                text.push_str(&format!("  models unavailable: {error}\n"));
            }
            text
        })
        .collect()
}

pub fn show_providers(config: &AppConfig, json: bool) -> anyhow::Result<()> {
    let report = probe(config, None)?;
    let now = super::now();
    let mut rows = Vec::new();
    for p in &config.providers {
        let status = report.statuses.get(&p.id);
        let mut models = Vec::new();
        let mut error = None;
        if status.is_some_and(|s| s.is_ready()) {
            if let Some(a) = report.adapters.iter().find(|a| a.adapter().id() == p.id) {
                match a.adapter().list_models() {
                    Ok(m) => models = m.into_iter().map(|m| m.id).collect(),
                    Err(e) => error = Some(e.to_string()),
                }
            }
        }
        rows.push(ProviderRow {
            id: p.id.clone(),
            display_name: p.display_name.clone(),
            kind: p.kind.label(),
            enabled: p.enabled,
            default_model: p.default_model.clone(),
            status: match (p.enabled, status) {
                (false, _) => "disabled".into(),
                (true, Some(status)) => status_label(status, now),
                (true, None) => "unknown".into(),
            },
            startup_state: if p.enabled {
                startup_label(report.startup.get(&p.id))
            } else {
                "not compared".into()
            },
            models,
            error,
        });
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        print!("{}", format_provider_rows(&rows));
        if rows.is_empty() {
            println!();
        }
    }
    Ok(())
}
fn safe_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "[invalid URL]".into();
    };
    if !matches!(scheme, "http" | "https") {
        return "[invalid URL]".into();
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.rsplit('@').next().unwrap_or("");
    format!("{scheme}://{host}/{}", path)
}

pub(super) fn format_mcp_list(
    servers: &std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
) -> String {
    use meh_protocol::mcp::ServerConfig;
    if servers.is_empty() {
        return "No MCP servers configured.".into();
    }
    servers
        .iter()
        .map(|(name, server)| match server {
            ServerConfig::Stdio { command, args, env } => format!(
                "{name}: stdio {command} ({} arguments; env: {})",
                args.len(),
                env.keys().cloned().collect::<Vec<_>>().join(", ")
            ),
            ServerConfig::Http { url } => format!("{name}: http {}", safe_url(url)),
            ServerConfig::HttpWithHeaders { url, headers } => format!(
                "{name}: http {} (headers: {})",
                safe_url(url),
                headers
                    .keys()
                    .map(|key| format!("{key}: [redacted]"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn show_mcp_list() -> anyhow::Result<()> {
    let servers = super::merged_mcp_servers(&std::env::current_dir()?, Default::default())?;
    println!("{}", format_mcp_list(&servers));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redeem_reset_ticket_executes_and_records_manual_ticket() {
        use meh_core::{ResetEvent, ResetEventKind, ResetTicket, UsageSnapshot};
        use std::sync::Mutex;
        struct Mock {
            config: meh_core::ProviderConfig,
            used: Mutex<bool>,
        }
        impl meh_providers::ProviderAdapter for Mock {
            fn config(&self) -> &meh_core::ProviderConfig {
                &self.config
            }
            fn health_check(&self) -> meh_core::Result<meh_core::ProviderStatus> {
                Ok(meh_core::ProviderStatus::Ready)
            }
            fn list_models(&self) -> meh_core::Result<Vec<meh_core::ModelInfo>> {
                Ok(vec![])
            }
            fn complete(
                &self,
                _: meh_providers::CompletionRequest,
            ) -> meh_core::Result<meh_providers::CompletionResponse> {
                unreachable!()
            }
        }
        impl meh_providers::UsageTracker for Mock {
            fn fetch_usage(&self) -> meh_core::Result<UsageSnapshot> {
                let used = *self.used.lock().unwrap();
                Ok(UsageSnapshot {
                    provider_id: "p".into(),
                    captured_at_unix: 1,
                    windows: vec![],
                    reset_tickets: vec![ResetTicket {
                        id: "t".into(),
                        label: "5-hour reset".into(),
                        remaining_count: Some(if used { 0 } else { 1 }),
                        eligible: true,
                        note: None,
                    }],
                    source_note: None,
                })
            }
            fn use_reset_ticket(&self, ticket_id: &str) -> meh_core::Result<UsageSnapshot> {
                assert_eq!(ticket_id, "t");
                *self.used.lock().unwrap() = true;
                self.fetch_usage()
            }
        }
        #[derive(Default)]
        struct Sink(Mutex<Vec<ResetEvent>>);
        impl meh_providers::usage_service::ResetEventSink for Sink {
            fn record(&self, event: &ResetEvent) -> meh_core::Result<()> {
                self.0.lock().unwrap().push(event.clone());
                Ok(())
            }
        }
        let mock = Mock {
            config: serde_json::from_value(serde_json::json!({
                "id": "p", "display_name": "P", "kind": "claude_cli"
            }))
            .unwrap(),
            used: Mutex::new(false),
        };
        let sink = Sink::default();
        let mut service = super::super::UsageService::new(
            vec![super::super::Provider {
                adapter: &mock,
                tracker: Some(&mock),
            }],
            &sink,
        );
        let output = redeem_reset_ticket(&mut service, "p", "t", 10).unwrap();
        assert!(
            output.starts_with("Redeemed reset ticket: 5-hour reset"),
            "{output}"
        );
        assert!(*mock.used.lock().unwrap());
        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, ResetEventKind::ManualTicket);
        assert_eq!(events[0].provider_id, "p");
        drop(events);
        // A second redemption is rejected: the ticket now has zero remaining.
        assert!(redeem_reset_ticket(&mut service, "p", "t", 11).is_err());
    }
    #[test]
    fn mcp_secrets_are_redacted() {
        use meh_protocol::mcp::ServerConfig;
        let servers = [
            (
                "a".into(),
                ServerConfig::Stdio {
                    command: "test".into(),
                    args: vec![],
                    env: [("KEY".into(), "envsecret".into())].into(),
                },
            ),
            (
                "b".into(),
                ServerConfig::HttpWithHeaders {
                    url: "https://user:pass@example.com/path?token=querysecret#secret".into(),
                    headers: [("Authorization".into(), "headersecret".into())].into(),
                },
            ),
        ]
        .into();
        let result = format_mcp_list(&servers);
        for secret in ["envsecret", "headersecret", "querysecret", "user:pass"] {
            assert!(!result.contains(secret));
        }
    }

    #[test]
    fn durations_are_compact() {
        assert_eq!(format_duration(30), "<1m");
        assert_eq!(format_duration(125), "2m");
        assert_eq!(format_duration(2 * 3600 + 13 * 60), "2h 13m");
        assert_eq!(format_duration(3 * 86_400 + 4 * 3600), "3d 4h");
    }

    #[test]
    fn usage_report_shows_windows_countdown_and_tickets() {
        use meh_core::{QuotaWindow, QuotaWindowKind, ResetTicket, StartupProviderState};
        let usage = meh_core::UsageSnapshot {
            provider_id: "p".into(),
            captured_at_unix: 1_000,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::Session5h,
                label: "session".into(),
                used_percent: 42.0,
                remaining_secs: None,
                reset_at_unix: Some(1_000 + 2 * 3600 + 13 * 60),
            }],
            reset_tickets: vec![
                ResetTicket {
                    id: "t".into(),
                    label: "bonus".into(),
                    remaining_count: Some(2),
                    eligible: true,
                    note: None,
                },
                ResetTicket {
                    id: "x".into(),
                    label: "spent".into(),
                    remaining_count: Some(0),
                    eligible: true,
                    note: None,
                },
            ],
            source_note: None,
        };
        let text = format_usage_entry(
            "p",
            &meh_core::ProviderStatus::Ready,
            Some(&StartupProviderState::RecoveredSinceLastSession {
                previous_window: "5h".into(),
            }),
            Some(&usage),
            None,
            1_000,
        );
        assert!(text.contains("status:  ready"));
        assert!(text.contains("RecoveredSinceLastSession"));
        assert!(text.contains("42.0% used, resets in 2h 13m"));
        assert!(text.contains("reset ticket: bonus (2 left)"));
        assert!(!text.contains("spent"));
        assert!(!text.contains("no live quota data"));
    }

    #[test]
    fn usage_report_is_honest_without_quota_data() {
        let status = meh_core::ProviderStatus::RateLimited {
            window: "rpm".into(),
            remaining_secs: Some(90),
            reset_at_unix: None,
            reason: None,
        };
        let text = format_usage_entry("p", &status, None, None, Some("HTTP 404"), 0);
        assert!(text.contains("rate limited (rpm), resets in 1m"));
        assert!(text.contains("no live quota data"));
        assert!(text.contains("usage error: HTTP 404"));
        assert!(!text.contains('%'));
    }

    #[test]
    fn provider_rows_serialize_expected_shape() {
        let rows = vec![ProviderRow {
            id: "p".into(),
            display_name: "P".into(),
            kind: "Gemini",
            enabled: true,
            default_model: Some("m".into()),
            status: "ready".into(),
            startup_state: "Ready".into(),
            models: vec!["m".into(), "n".into()],
            error: None,
        }];
        let value = serde_json::to_value(&rows).unwrap();
        let row = &value[0];
        for key in [
            "id",
            "display_name",
            "kind",
            "enabled",
            "default_model",
            "status",
            "startup_state",
            "models",
            "error",
        ] {
            assert!(row.get(key).is_some(), "missing {key}");
        }
        assert_eq!(row["models"][1], "n");
        let text = format_provider_rows(&rows);
        assert!(text.contains("- p (P) [Gemini]"));
        assert!(text.contains("models:  m, n"));
        assert!(format_provider_rows(&[]).contains("No providers configured yet"));
    }
}
