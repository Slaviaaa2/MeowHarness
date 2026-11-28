use meh_core::{ProviderStatus, ResetEvent, ResetEventKind};
use std::collections::HashMap;

/// Live alert emitted when a rate-limited provider recovers capacity mid-session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryAlert {
    pub provider_id: String,
    pub event: ResetEvent,
    pub unexpected: bool,
}

/// Tracks provider statuses across polls and detects normal vs. unexpected/special resets.
#[derive(Default, Clone)]
pub struct ResetDetector {
    last_statuses: HashMap<String, ProviderStatus>,
}

impl ResetDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe a new `ProviderStatus` at `now_unix` and emit a `RecoveryAlert` if
    /// the provider transitioned from `RateLimited` -> `Ready`.
    pub fn observe(
        &mut self,
        provider_id: &str,
        new_status: ProviderStatus,
        now_unix: i64,
    ) -> Option<RecoveryAlert> {
        let prev = self
            .last_statuses
            .insert(provider_id.to_string(), new_status.clone());
        match (prev, new_status) {
            (
                Some(ProviderStatus::RateLimited {
                    window,
                    reset_at_unix,
                    ..
                }),
                ProviderStatus::Ready,
            ) => {
                let scheduled = classify_scheduled_window(&window);
                let unexpected =
                    reset_at_unix.is_none_or(|eta| now_unix < eta) || scheduled.is_none();
                let kind = if unexpected {
                    ResetEventKind::SpecialDetected
                } else {
                    scheduled.expect("known window")
                };
                let note = if unexpected {
                    format!("Unexpected/early capacity recovery detected for {window} window")
                } else {
                    format!("Scheduled {window} window reset completed")
                };
                Some(RecoveryAlert {
                    provider_id: provider_id.to_string(),
                    event: ResetEvent::new(provider_id, kind, window, note, now_unix),
                    unexpected,
                })
            }
            _ => None,
        }
    }
}

fn classify_scheduled_window(window: &str) -> Option<ResetEventKind> {
    let lower = window.to_ascii_lowercase();
    if lower.contains("1w") || lower.contains("week") {
        Some(ResetEventKind::Scheduled1w)
    } else if lower.contains("1m") || lower.contains("month") {
        Some(ResetEventKind::Scheduled1m)
    } else if lower.contains("5h") || lower.contains("5 hour") {
        Some(ResetEventKind::Scheduled5h)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_special_detected_on_early_recovery() {
        let mut detector = ResetDetector::new();
        let _ = detector.observe(
            "claude-cli",
            ProviderStatus::RateLimited {
                window: "5h".into(),
                remaining_secs: Some(3600),
                reset_at_unix: Some(2_000),
                reason: None,
            },
            1_000,
        );

        let alert = detector
            .observe("claude-cli", ProviderStatus::Ready, 1_200)
            .expect("should emit recovery alert");
        assert!(alert.unexpected);
        assert_eq!(alert.event.kind, ResetEventKind::SpecialDetected);
    }

    #[test]
    fn emits_scheduled_5h_after_eta() {
        let mut detector = ResetDetector::new();
        let _ = detector.observe(
            "chatgpt-oauth",
            ProviderStatus::RateLimited {
                window: "5h".into(),
                remaining_secs: Some(60),
                reset_at_unix: Some(1_060),
                reason: None,
            },
            1_000,
        );

        let alert = detector
            .observe("chatgpt-oauth", ProviderStatus::Ready, 1_100)
            .expect("should emit scheduled reset");
        assert!(!alert.unexpected);
        assert_eq!(alert.event.kind, ResetEventKind::Scheduled5h);
    }
}
