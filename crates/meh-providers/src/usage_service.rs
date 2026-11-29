//! Provider polling and reset orchestration. Persistence is injected to keep the
//! provider crate independent of the storage implementation.
use crate::{ProviderAdapter, RecoveryAlert, ResetDetector, UsageTracker};
use meh_config::startup::{compute_startup_diff, LastSessionSnapshot};
use meh_core::{
    MehError, ProviderStatus, ResetEvent, ResetEventKind, Result, StartupProviderState,
    UsageSnapshot,
};
use std::collections::{HashMap, HashSet};
use std::sync::{
    mpsc::{self, Receiver, Sender},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Durable event sink supplied by the application. Recording must succeed before
/// an alert is published or a successfully executed reset is reported.
pub trait ResetEventSink {
    fn record(&self, event: &ResetEvent) -> Result<()>;
}

/// Record a ticket the user says was already used outside Meow Harness.
/// This does not call the provider or change a quota reading.
pub fn record_external_ticket(
    sink: &dyn ResetEventSink,
    provider: &meh_core::ProviderConfig,
    ticket_label: &str,
    note: &str,
    now_unix: i64,
) -> Result<ResetEvent> {
    let label = ticket_label.trim();
    if provider.id.trim().is_empty() || label.is_empty() {
        return Err(MehError::Config(
            "provider and ticket label are required".into(),
        ));
    }
    let note = note.trim();
    let note = if note.is_empty() {
        "Recorded by user as used externally".to_owned()
    } else {
        format!("Recorded by user as used externally: {note}")
    };
    let event = ResetEvent::new(
        &provider.id,
        ResetEventKind::ManualTicket,
        label,
        note,
        now_unix,
    );
    sink.record(&event)?;
    Ok(event)
}

pub struct Provider<'a> {
    pub adapter: &'a dyn ProviderAdapter,
    pub tracker: Option<&'a dyn UsageTracker>,
}

#[derive(Debug)]
pub struct ProviderReading {
    pub provider_id: String,
    pub status: ProviderStatus,
    pub usage: Option<UsageSnapshot>,
    pub usage_error: Option<String>,
    /// Time the retained snapshot was fetched.
    pub usage_fetched_at_unix: Option<i64>,
    /// Whether the returned snapshot was retained from an earlier poll.
    pub usage_stale: bool,
    /// Earliest scheduled retry after a rate limit.
    pub usage_backoff_until_unix: Option<i64>,
}

/// Minimum interval between automatic usage requests.
pub const USAGE_TTL_SECS: i64 = 120;

/// Identify a usage endpoint rate limit.
pub fn is_rate_limit_error(error: &MehError) -> bool {
    matches!(error, MehError::RateLimited { .. }) || {
        let text = error.to_string().to_lowercase();
        text.contains("429") || text.contains("rate limit")
    }
}

#[derive(Default)]
struct UsageState {
    snapshot: Option<UsageSnapshot>,
    last_success: Option<i64>,
    error: Option<String>,
    next: i64,
    limits: u32,
}

pub struct UsageService<'a> {
    providers: Vec<Provider<'a>>,
    detector: ResetDetector,
    recovery_logged: HashSet<String>,
    explicit_limits: HashMap<String, ProviderStatus>,
    sink: &'a dyn ResetEventSink,
    subscribers: Vec<Sender<RecoveryAlert>>,
    usage_state: HashMap<String, UsageState>,
}

impl<'a> UsageService<'a> {
    pub fn new(providers: Vec<Provider<'a>>, sink: &'a dyn ResetEventSink) -> Self {
        Self {
            providers,
            detector: ResetDetector::new(),
            recovery_logged: HashSet::new(),
            explicit_limits: HashMap::new(),
            sink,
            subscribers: Vec::new(),
            usage_state: HashMap::new(),
        }
    }

    pub fn subscribe(&mut self, sender: Sender<RecoveryAlert>) {
        self.subscribers.push(sender);
    }

    /// Restore prior inference limits without treating a model-list probe as recovery.
    pub fn restore_inference_limits(&mut self, previous: &LastSessionSnapshot) {
        for provider in &self.providers {
            let id = provider.adapter.id();
            if !provider.adapter.config().enabled
                || self.explicit_limits.contains_key(id)
                || self.recovery_logged.contains(id)
            {
                continue;
            }
            if let Some(status @ ProviderStatus::RateLimited { window, .. }) =
                previous.statuses.get(id)
            {
                if window == "inference" {
                    self.detector
                        .observe(id, status.clone(), previous.captured_at_unix);
                    self.explicit_limits.insert(id.to_owned(), status.clone());
                }
            }
        }
    }

    /// Preserve unverified inference limits when persisting a session snapshot,
    /// even if the current health probe reports an authentication or network error.
    pub fn snapshot_statuses(
        &mut self,
        mut statuses: HashMap<String, ProviderStatus>,
        now_unix: i64,
    ) -> HashMap<String, ProviderStatus> {
        for (id, status) in &self.explicit_limits {
            let mut status = status.clone();
            if let ProviderStatus::RateLimited {
                remaining_secs,
                reset_at_unix: Some(eta),
                ..
            } = &mut status
            {
                *remaining_secs = Some(eta.saturating_sub(now_unix).max(0) as u64);
            }
            statuses.insert(id.clone(), status);
        }
        statuses
    }

    /// Record a 429 observed by an actual inference request. Model-list health
    /// checks alone cannot prove that inference quota has recovered.
    pub fn observe_rate_limit(
        &mut self,
        provider_id: &str,
        retry_after_secs: Option<u64>,
        now_unix: i64,
    ) {
        let reset_at_unix = retry_after_secs
            .and_then(|seconds| i64::try_from(seconds).ok())
            .and_then(|seconds| now_unix.checked_add(seconds));
        let status = ProviderStatus::RateLimited {
            window: "inference".into(),
            remaining_secs: retry_after_secs,
            reset_at_unix,
            reason: None,
        };
        self.detector.observe(provider_id, status.clone(), now_unix);
        self.recovery_logged.remove(provider_id);
        self.explicit_limits.insert(provider_id.to_owned(), status);
    }
    /// A successful inference probe confirms recovery. Persist before publishing.
    pub fn confirm_inference_recovery(&mut self, provider_id: &str, now_unix: i64) -> Result<()> {
        if !self.explicit_limits.contains_key(provider_id) {
            return Ok(());
        }
        let previous = self.detector.clone();
        if let Some(alert) = self
            .detector
            .observe(provider_id, ProviderStatus::Ready, now_unix)
        {
            if let Err(error) = self.sink.record(&alert.event) {
                self.detector = previous;
                return Err(error);
            }
            self.recovery_logged.insert(provider_id.to_owned());
            self.subscribers
                .retain(|sender| sender.send(alert.clone()).is_ok());
        }
        self.explicit_limits.remove(provider_id);
        Ok(())
    }

    /// Probe enabled providers independently, preserving failures as offline readings.
    pub fn poll(&mut self, now_unix: i64) -> Result<Vec<ProviderReading>> {
        self.poll_with_options(now_unix, false)
    }

    /// Poll providers, optionally bypassing usage TTL and backoff.
    pub fn poll_with_options(
        &mut self,
        now_unix: i64,
        force_usage_refresh: bool,
    ) -> Result<Vec<ProviderReading>> {
        let mut readings = Vec::new();
        for provider in &self.providers {
            if !provider.adapter.config().enabled {
                continue;
            }
            let id = provider.adapter.id();
            let status =
                provider
                    .adapter
                    .health_check()
                    .unwrap_or_else(|e| ProviderStatus::Offline {
                        reason: e.to_string(),
                    });
            let explicitly_limited = self.explicit_limits.get(id);
            let status = if status.is_ready() || status.is_rate_limited() {
                explicitly_limited.cloned().unwrap_or(status)
            } else {
                status
            };
            let status = match status {
                ProviderStatus::RateLimited {
                    window,
                    remaining_secs,
                    reset_at_unix,
                    reason,
                } => ProviderStatus::RateLimited {
                    window,
                    remaining_secs: reset_at_unix
                        .map(|eta| eta.saturating_sub(now_unix).max(0) as u64)
                        .or(remaining_secs),
                    reset_at_unix,
                    reason,
                },
                other => other,
            };
            let state = self.usage_state.entry(id.to_owned()).or_default();
            let mut fetched = false;
            if let Some(tracker) = provider.tracker {
                if force_usage_refresh
                    || state.last_success.is_none() && state.error.is_none()
                    || now_unix >= state.next
                {
                    match tracker.fetch_usage() {
                        Ok(snapshot) => {
                            state.snapshot = Some(snapshot);
                            state.last_success = Some(now_unix);
                            state.error = None;
                            state.limits = 0;
                            state.next = now_unix.saturating_add(USAGE_TTL_SECS);
                            fetched = true;
                        }
                        Err(error) => {
                            if is_rate_limit_error(&error) {
                                state.limits = state.limits.saturating_add(1);
                                let delay = 120_i64
                                    .saturating_mul(1_i64 << state.limits.saturating_sub(1).min(3))
                                    .min(900);
                                state.next = now_unix.saturating_add(delay);
                            } else {
                                state.limits = 0;
                                state.next = now_unix.saturating_add(USAGE_TTL_SECS);
                            }
                            state.error = Some(error.to_string());
                        }
                    }
                }
            }
            let usage = state.snapshot.clone();
            let usage_error = state.error.clone();
            let usage_fetched_at_unix = state.last_success;
            let usage_stale = usage.is_some() && !fetched;
            let usage_backoff_until_unix = (state.limits > 0).then_some(state.next);
            if status.is_rate_limited() {
                self.recovery_logged.remove(id);
            }
            let previous_detector = self.detector.clone();
            // Retain the inference limit across offline/auth failures until inference succeeds.
            let alert = if explicitly_limited.is_none() {
                self.detector.observe(id, status.clone(), now_unix)
            } else {
                None
            };
            if let Some(alert) = alert {
                if let Err(error) = self.sink.record(&alert.event) {
                    self.detector = previous_detector;
                    return Err(error);
                }
                self.recovery_logged.insert(id.to_owned());
                self.subscribers
                    .retain(|sender| sender.send(alert.clone()).is_ok());
            }
            readings.push(ProviderReading {
                provider_id: id.into(),
                status,
                usage,
                usage_error,
                usage_fetched_at_unix,
                usage_stale,
                usage_backoff_until_unix,
            });
        }
        Ok(readings)
    }

    /// Probe and compare with the prior session, including known eligible tickets.
    pub fn startup_report(
        &mut self,
        previous: &LastSessionSnapshot,
        now_unix: i64,
    ) -> Result<HashMap<String, StartupProviderState>> {
        self.restore_inference_limits(previous);
        let readings = self.poll(now_unix)?;
        self.startup_report_for_readings(previous, &readings, now_unix)
    }

    /// Classify and record startup transitions using the readings already obtained by the caller.
    pub fn startup_report_for_readings(
        &mut self,
        previous: &LastSessionSnapshot,
        readings: &[ProviderReading],
        now_unix: i64,
    ) -> Result<HashMap<String, StartupProviderState>> {
        self.restore_inference_limits(previous);
        let mut report = HashMap::new();
        for reading in readings {
            let ticket = reading.usage.as_ref().is_some_and(|u| {
                u.reset_tickets
                    .iter()
                    .any(|t| t.eligible && t.remaining_count != Some(0))
            });
            let old = previous.statuses.get(&reading.provider_id);
            let status = if reading.status.is_ready() || reading.status.is_rate_limited() {
                self.explicit_limits
                    .get(&reading.provider_id)
                    .unwrap_or(&reading.status)
            } else {
                &reading.status
            };
            let mut status = status.clone();
            if let ProviderStatus::RateLimited {
                remaining_secs,
                reset_at_unix: Some(eta),
                ..
            } = &mut status
            {
                *remaining_secs = Some(eta.saturating_sub(now_unix).max(0) as u64);
            }
            let state = compute_startup_diff(old, &status, ticket);
            if matches!(
                state,
                StartupProviderState::RecoveredSinceLastSession { .. }
            ) && !self.recovery_logged.contains(&reading.provider_id)
            {
                // Classify the reset using the previous session's original deadline.
                let mut detector = ResetDetector::new();
                if let Some(status) = old {
                    detector.observe(
                        &reading.provider_id,
                        status.clone(),
                        previous.captured_at_unix,
                    );
                }
                if let Some(alert) = detector.observe(&reading.provider_id, status, now_unix) {
                    self.sink.record(&alert.event)?;
                    self.recovery_logged.insert(reading.provider_id.clone());
                    self.subscribers
                        .retain(|sender| sender.send(alert.clone()).is_ok());
                }
            }
            report.insert(reading.provider_id.clone(), state);
        }
        Ok(report)
    }

    /// Obtain a fresh confirmation payload before executing a ticket.
    pub fn prepare_reset(&self, provider_id: &str, ticket_id: &str) -> Result<ResetConfirmation> {
        let provider = self
            .providers
            .iter()
            .find(|p| p.adapter.id() == provider_id && p.adapter.config().enabled)
            .ok_or_else(|| unavailable(provider_id, "provider is not enabled"))?;
        let tracker = provider
            .tracker
            .ok_or_else(|| unavailable(provider_id, "reset tickets are unsupported"))?;
        let snapshot = tracker.fetch_usage()?;
        let ticket = snapshot
            .reset_tickets
            .iter()
            .find(|t| t.id == ticket_id && t.eligible && t.remaining_count != Some(0))
            .ok_or_else(|| unavailable(provider_id, "ticket is unavailable or ineligible"))?;
        Ok(ResetConfirmation {
            provider_id: provider_id.into(),
            ticket_id: ticket_id.into(),
            label: ticket.label.clone(),
        })
    }

    /// Caller must obtain explicit user confirmation of the prepared payload.
    pub fn execute_reset(
        &mut self,
        confirmation: &ResetConfirmation,
        now_unix: i64,
    ) -> Result<UsageSnapshot> {
        let current = self.prepare_reset(&confirmation.provider_id, &confirmation.ticket_id)?;
        if current.label != confirmation.label {
            return Err(unavailable(
                &confirmation.provider_id,
                "ticket changed since confirmation",
            ));
        }
        let provider = self
            .providers
            .iter()
            .find(|p| p.adapter.id() == confirmation.provider_id)
            .expect("prepared provider exists");
        let tracker = provider.tracker.expect("prepared tracker exists");
        let snapshot = tracker.use_reset_ticket(&confirmation.ticket_id)?;
        self.explicit_limits.remove(&confirmation.provider_id);
        let event = ResetEvent::new(
            &confirmation.provider_id,
            ResetEventKind::ManualTicket,
            &confirmation.label,
            "Manual reset ticket used",
            now_unix,
        );
        self.sink.record(&event)?;
        Ok(snapshot)
    }
}

/// Owned adapters for a background monitor. A tracker may share the adapter's Arc.
pub struct MonitoredProvider {
    pub adapter: Arc<dyn ProviderAdapter>,
    pub tracker: Option<Arc<dyn UsageTracker>>,
}

/// Events emitted after each probe; failures are reported and the next probe retries.
#[derive(Debug)]
pub enum MonitorEvent {
    Startup(HashMap<String, StartupProviderState>),
    Readings(Vec<ProviderReading>),
    Recovery(RecoveryAlert),
    Error(String),
}

/// An interruptible polling worker. Dropping it requests shutdown and joins the worker.
pub struct UsageMonitor {
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
    pub events: Receiver<MonitorEvent>,
}
impl UsageMonitor {
    /// Starts immediately. A sink must durably record reset events before returning success.
    pub fn start(
        providers: Vec<MonitoredProvider>,
        sink: Arc<dyn ResetEventSink + Send + Sync>,
        interval: Duration,
        previous: Option<LastSessionSnapshot>,
    ) -> Result<Self> {
        if interval.is_zero() {
            return Err(MehError::Config("poll interval must be positive".into()));
        }
        let (stop, stop_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("meh-usage-poller".into())
            .spawn(move || {
                let borrowed = providers
                    .iter()
                    .map(|p| Provider {
                        adapter: p.adapter.as_ref(),
                        tracker: p.tracker.as_deref(),
                    })
                    .collect();
                let mut service = UsageService::new(borrowed, sink.as_ref());
                let (alert_tx, alert_rx) = mpsc::channel();
                service.subscribe(alert_tx);
                let mut previous = previous;
                loop {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                        .min(i64::MAX as u64) as i64;
                    let result = if let Some(snapshot) = previous.as_ref() {
                        match service.startup_report(snapshot, now) {
                            Ok(report) => {
                                previous = None;
                                Ok(MonitorEvent::Startup(report))
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        service.poll(now).map(MonitorEvent::Readings)
                    };
                    for alert in alert_rx.try_iter() {
                        let _ = event_tx.send(MonitorEvent::Recovery(alert));
                    }
                    let event = result.unwrap_or_else(|e| MonitorEvent::Error(e.to_string()));
                    if event_tx.send(event).is_err() {
                        break;
                    }
                    match stop_rx.recv_timeout(interval) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .map_err(MehError::Io)?;
        Ok(Self {
            stop,
            worker: Some(worker),
            events,
        })
    }
    pub fn stop(mut self) {
        self.shutdown();
    }
    fn shutdown(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for UsageMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetConfirmation {
    pub provider_id: String,
    pub ticket_id: String,
    pub label: String,
}

fn unavailable(provider: &str, message: &str) -> MehError {
    MehError::ProviderUnavailable {
        provider: provider.into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompletionRequest, CompletionResponse};
    use meh_core::{AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ResetTicket, TokenUsage};
    use std::sync::Mutex;

    struct Mock {
        config: ProviderConfig,
        status: Mutex<ProviderStatus>,
    }
    impl ProviderAdapter for Mock {
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(self.status.lock().unwrap().clone())
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse> {
            Ok(CompletionResponse {
                text: String::new(),
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls: vec![],
            })
        }
    }
    impl UsageTracker for Mock {
        fn fetch_usage(&self) -> Result<UsageSnapshot> {
            Ok(UsageSnapshot {
                provider_id: "p".into(),
                captured_at_unix: 0,
                windows: vec![],
                reset_tickets: vec![ResetTicket {
                    id: "t".into(),
                    label: "ticket".into(),
                    remaining_count: Some(1),
                    eligible: true,
                    note: None,
                }],
                source_note: None,
            })
        }
        fn use_reset_ticket(&self, _: &str) -> Result<UsageSnapshot> {
            let mut s = self.fetch_usage()?;
            s.reset_tickets[0].remaining_count = Some(0);
            Ok(s)
        }
    }
    #[derive(Default)]
    struct Sink(Mutex<Vec<ResetEvent>>);
    impl ResetEventSink for Sink {
        fn record(&self, e: &ResetEvent) -> Result<()> {
            self.0.lock().unwrap().push(e.clone());
            Ok(())
        }
    }
    fn limited() -> ProviderStatus {
        ProviderStatus::RateLimited {
            window: "5h".into(),
            remaining_secs: Some(100),
            reset_at_unix: Some(200),
            reason: None,
        }
    }
    fn mock() -> Mock {
        Mock {
            config: ProviderConfig {
                id: "p".into(),
                display_name: "P".into(),
                kind: ProviderKind::CustomCli,
                enabled: true,
                base_url: None,
                default_model: None,
                command: None,
                args: vec![],
                auth_method: AuthMethod::None,
                reset_ticket_supported: true,
            },
            status: Mutex::new(limited()),
        }
    }
    #[test]
    fn usage_ttl_force_backoff_and_recovery() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Tracker(AtomicUsize);
        impl UsageTracker for Tracker {
            fn fetch_usage(&self) -> Result<UsageSnapshot> {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                if (1..=4).contains(&n) {
                    return Err(MehError::RateLimited {
                        provider: "p".into(),
                        retry_after_secs: None,
                        message: "rate limit".into(),
                    });
                }
                Ok(UsageSnapshot {
                    provider_id: "p".into(),
                    captured_at_unix: 0,
                    windows: vec![],
                    reset_tickets: vec![],
                    source_note: None,
                })
            }
            fn use_reset_ticket(&self, _: &str) -> Result<UsageSnapshot> {
                self.fetch_usage()
            }
        }
        let provider = mock();
        let tracker = Tracker(AtomicUsize::new(0));
        let sink = Sink::default();
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &provider,
                tracker: Some(&tracker),
            }],
            &sink,
        );
        assert!(!service.poll(0).unwrap()[0].usage_stale);
        assert!(service.poll(1).unwrap()[0].usage_stale);
        assert_eq!(tracker.0.load(Ordering::SeqCst), 1);
        for (now, delay) in [(1, 120), (2, 240), (3, 480), (4, 900)] {
            let reading = service.poll_with_options(now, true).unwrap().remove(0);
            assert!(reading.usage.is_some() && reading.usage_error.is_some());
            assert_eq!(reading.usage_backoff_until_unix, Some(now + delay));
        }
        let reading = service.poll_with_options(5, true).unwrap().remove(0);
        assert!(reading.usage_error.is_none() && !reading.usage_stale);
    }
    #[test]
    fn restored_inference_limit_survives_health_probes_and_offline_restart() {
        let provider = mock();
        *provider.status.lock().unwrap() = ProviderStatus::Ready;
        let sink = Sink::default();
        let previous = LastSessionSnapshot {
            captured_at_unix: 100,
            statuses: HashMap::from([(
                "p".into(),
                ProviderStatus::RateLimited {
                    window: "inference".into(),
                    remaining_secs: Some(100),
                    reset_at_unix: Some(200),
                    reason: None,
                },
            )]),
        };
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &provider,
                tracker: None,
            }],
            &sink,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        service.subscribe(sender);
        let report = service.startup_report(&previous, 150).unwrap();
        assert!(
            matches!(&report["p"], StartupProviderState::StillRateLimited { window, remaining_secs: Some(50), .. } if window == "inference")
        );
        assert!(sink.0.lock().unwrap().is_empty());
        assert!(receiver.try_recv().is_err());
        *provider.status.lock().unwrap() = ProviderStatus::Offline {
            reason: "network".into(),
        };
        let readings = service.poll(160).unwrap();
        assert!(matches!(readings[0].status, ProviderStatus::Offline { .. }));
        let statuses = service.snapshot_statuses(
            HashMap::from([("p".into(), readings[0].status.clone())]),
            160,
        );
        assert!(matches!(
            &statuses["p"],
            ProviderStatus::RateLimited {
                remaining_secs: Some(40),
                ..
            }
        ));
        let resumed = LastSessionSnapshot {
            captured_at_unix: 160,
            statuses,
        };
        drop(service);
        *provider.status.lock().unwrap() = ProviderStatus::Ready;
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &provider,
                tracker: None,
            }],
            &sink,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        service.subscribe(sender);
        let report = service.startup_report(&resumed, 250).unwrap();
        assert!(matches!(
            &report["p"],
            StartupProviderState::StillRateLimited {
                remaining_secs: Some(0),
                ..
            }
        ));
        assert!(sink.0.lock().unwrap().is_empty());
        service.confirm_inference_recovery("p", 251).unwrap();
        assert_eq!(
            receiver.recv().unwrap().event.kind,
            ResetEventKind::SpecialDetected
        );
        assert_eq!(sink.0.lock().unwrap().len(), 1);
        assert!(service.poll(252).unwrap()[0].status.is_ready());
    }
    #[test]
    fn explicit_recovery_persistence_failure_keeps_limit_for_retry() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Flaky(AtomicBool, Mutex<Vec<ResetEvent>>);
        impl ResetEventSink for Flaky {
            fn record(&self, event: &ResetEvent) -> Result<()> {
                if self.0.swap(false, Ordering::SeqCst) {
                    return Err(MehError::Storage("temporary".into()));
                }
                self.1.lock().unwrap().push(event.clone());
                Ok(())
            }
        }
        let provider = mock();
        *provider.status.lock().unwrap() = ProviderStatus::Ready;
        let sink = Flaky(AtomicBool::new(true), Mutex::new(Vec::new()));
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &provider,
                tracker: None,
            }],
            &sink,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        service.subscribe(sender);
        service.observe_rate_limit("p", None, 100);
        assert!(service.confirm_inference_recovery("p", 110).is_err());
        assert!(service.poll(111).unwrap()[0].status.is_rate_limited());
        assert!(receiver.try_recv().is_err());
        service.confirm_inference_recovery("p", 112).unwrap();
        assert_eq!(receiver.try_recv().unwrap().event.provider_id, "p");
        assert_eq!(sink.1.lock().unwrap().len(), 1);
    }

    #[test]
    fn explicit_inference_limit_requires_successful_probe_before_recovery() {
        let provider = mock();
        *provider.status.lock().unwrap() = ProviderStatus::Ready;
        let sink = Sink::default();
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &provider,
                tracker: None,
            }],
            &sink,
        );
        let (sender, receiver) = std::sync::mpsc::channel();
        service.subscribe(sender);
        service.poll(100).unwrap();
        service.observe_rate_limit("p", Some(10), 100);
        assert!(service.poll(120).unwrap()[0].status.is_rate_limited());
        assert!(receiver.try_recv().is_err());
        assert!(sink.0.lock().unwrap().is_empty());
        service.confirm_inference_recovery("p", 121).unwrap();
        let alert = receiver.try_recv().unwrap();
        assert_eq!(alert.event.kind, ResetEventKind::SpecialDetected);
        assert_eq!(sink.0.lock().unwrap().len(), 1);
        assert!(service.poll(122).unwrap()[0].status.is_ready());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn monitor_polls_and_retries_failed_persistence_before_notifying() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct FlakySink {
            fail: AtomicBool,
            events: Mutex<Vec<ResetEvent>>,
        }
        impl ResetEventSink for FlakySink {
            fn record(&self, event: &ResetEvent) -> Result<()> {
                if self.fail.swap(false, Ordering::SeqCst) {
                    return Err(MehError::Storage("temporary failure".into()));
                }
                self.events.lock().unwrap().push(event.clone());
                Ok(())
            }
        }
        let mock = Arc::new(mock());
        let sink = Arc::new(FlakySink {
            fail: AtomicBool::new(true),
            events: Mutex::new(Vec::new()),
        });
        let monitor = UsageMonitor::start(
            vec![MonitoredProvider {
                adapter: mock.clone(),
                tracker: Some(mock.clone()),
            }],
            sink.clone(),
            Duration::from_millis(10),
            None,
        )
        .unwrap();
        assert!(matches!(
            monitor.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            MonitorEvent::Readings(_)
        ));
        *mock.status.lock().unwrap() = ProviderStatus::Ready;
        loop {
            match monitor.events.recv_timeout(Duration::from_secs(2)).unwrap() {
                MonitorEvent::Error(_) => break,
                MonitorEvent::Readings(_) => continue,
                other => panic!("unexpected event before persistence failure: {other:?}"),
            }
        }
        assert!(sink.events.lock().unwrap().is_empty());
        assert!(matches!(
            monitor.events.recv_timeout(Duration::from_secs(2)).unwrap(),
            MonitorEvent::Recovery(_)
        ));
        assert_eq!(sink.events.lock().unwrap().len(), 1);
        monitor.stop();
    }
    #[test]
    fn startup_recovery_is_recorded_once_and_retried_after_failure() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct OnceFail {
            fail: AtomicBool,
            events: Mutex<Vec<ResetEvent>>,
        }
        impl ResetEventSink for OnceFail {
            fn record(&self, event: &ResetEvent) -> Result<()> {
                if self.fail.swap(false, Ordering::SeqCst) {
                    return Err(MehError::Storage("temporary".into()));
                }
                self.events.lock().unwrap().push(event.clone());
                Ok(())
            }
        }
        let mock = mock();
        *mock.status.lock().unwrap() = ProviderStatus::Ready;
        let sink = OnceFail {
            fail: AtomicBool::new(true),
            events: Mutex::new(Vec::new()),
        };
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &mock,
                tracker: Some(&mock),
            }],
            &sink,
        );
        let previous = LastSessionSnapshot {
            captured_at_unix: 100,
            statuses: [("p".into(), limited())].into_iter().collect(),
        };
        assert!(service.startup_report(&previous, 150).is_err());
        assert!(sink.events.lock().unwrap().is_empty());
        let report = service.startup_report(&previous, 150).unwrap();
        assert!(matches!(
            report["p"],
            StartupProviderState::RecoveredSinceLastSession { .. }
        ));
        service.startup_report(&previous, 150).unwrap();
        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, ResetEventKind::SpecialDetected);
    }
    #[test]
    fn monitor_rejects_zero_interval() {
        assert!(matches!(
            UsageMonitor::start(vec![], Arc::new(Sink::default()), Duration::ZERO, None),
            Err(MehError::Config(_))
        ));
    }
    #[test]
    fn startup_recovery_and_live_alert_and_ticket_are_recorded() {
        let mock = mock();
        let sink = Sink::default();
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &mock,
                tracker: Some(&mock),
            }],
            &sink,
        );
        let (tx, rx) = std::sync::mpsc::channel();
        service.subscribe(tx);
        service.poll(100).unwrap();
        *mock.status.lock().unwrap() = ProviderStatus::Ready;
        let prev = LastSessionSnapshot {
            captured_at_unix: 100,
            statuses: [("p".into(), limited())].into_iter().collect(),
        };
        let report = service.startup_report(&prev, 150).unwrap();
        assert!(matches!(
            report["p"],
            StartupProviderState::RecoveredSinceLastSession { .. }
        ));
        assert_eq!(
            rx.try_recv().unwrap().event.kind,
            ResetEventKind::SpecialDetected
        );
        let confirmation = service.prepare_reset("p", "t").unwrap();
        service.observe_rate_limit("p", Some(30), 150);
        assert_eq!(
            service
                .execute_reset(&confirmation, 151)
                .unwrap()
                .reset_tickets[0]
                .remaining_count,
            Some(0)
        );
        assert!(service
            .snapshot_statuses(HashMap::new(), 151)
            .get("p")
            .is_none_or(|status| !status.is_rate_limited()));
        assert_eq!(
            sink.0
                .lock()
                .unwrap()
                .iter()
                .map(|e| e.kind)
                .collect::<Vec<_>>(),
            vec![
                ResetEventKind::SpecialDetected,
                ResetEventKind::ManualTicket
            ]
        );
    }
}
