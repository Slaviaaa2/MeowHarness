use crate::{global_meh_dir, new_tempfile};
use meh_core::{MehError, ProviderStatus, Result, StartupProviderState};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Snapshot of provider statuses saved at the end of each session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LastSessionSnapshot {
    pub captured_at_unix: i64,
    pub statuses: HashMap<String, ProviderStatus>,
}

impl LastSessionSnapshot {
    pub fn default_path() -> PathBuf {
        global_meh_dir().join("runtime/last_session_providers.json")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        serde_json::from_str(&raw).map_err(|_| {
            MehError::Config(format!("Invalid provider snapshot at {}", path.display()))
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let raw = serde_json::to_string_pretty(self)
            .map_err(|_| MehError::Config("Could not serialize provider snapshot".into()))?;
        let mut file = new_tempfile(path)?;
        file.write_all(raw.as_bytes())?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

/// Compare previous session snapshot against current provider status to highlight
/// providers that recovered since the previous session.
pub fn compute_startup_diff(
    previous: Option<&ProviderStatus>,
    current: &ProviderStatus,
    has_reset_ticket: bool,
) -> StartupProviderState {
    match (previous, current) {
        (Some(ProviderStatus::RateLimited { window, .. }), ProviderStatus::Ready) => {
            StartupProviderState::RecoveredSinceLastSession {
                previous_window: window.clone(),
            }
        }
        (_, ProviderStatus::Ready) => StartupProviderState::Ready,
        (
            Some(ProviderStatus::RateLimited { .. }),
            ProviderStatus::RateLimited {
                window,
                remaining_secs,
                ..
            },
        ) => StartupProviderState::StillRateLimited {
            window: window.clone(),
            remaining_secs: *remaining_secs,
            has_reset_ticket,
        },
        (
            _,
            ProviderStatus::RateLimited {
                window,
                remaining_secs,
                ..
            },
        ) => StartupProviderState::NewlyRateLimited {
            window: window.clone(),
            remaining_secs: *remaining_secs,
        },
        (_, ProviderStatus::AuthExpired { reason }) => {
            StartupProviderState::NeedsAttention(format!("Auth expired: {reason}"))
        }
        (_, ProviderStatus::Offline { reason }) => {
            StartupProviderState::NeedsAttention(format!("Offline: {reason}"))
        }
        (_, ProviderStatus::Disabled) => StartupProviderState::NeedsAttention("Disabled".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProviderStatus::{AuthExpired, Disabled, Offline, RateLimited, Ready};
    use StartupProviderState::{
        NeedsAttention, NewlyRateLimited, RecoveredSinceLastSession, StillRateLimited,
    };

    fn statuses() -> [ProviderStatus; 5] {
        [
            Ready,
            RateLimited {
                window: "5h".into(),
                remaining_secs: Some(3600),
                reset_at_unix: Some(1_700_000_000),
                reason: Some("quota exhausted".into()),
            },
            AuthExpired {
                reason: "session expired".into(),
            },
            Offline {
                reason: "connection refused".into(),
            },
            Disabled,
        ]
    }

    #[test]
    fn handles_all_startup_status_transitions() {
        let [ready, limited, expired, offline, disabled] = statuses();
        let current_limit = RateLimited {
            window: "1w".into(),
            remaining_secs: None,
            reset_at_unix: None,
            reason: None,
        };
        for (previous, was_limited) in [
            (None, false),
            (Some(&ready), false),
            (Some(&limited), true),
            (Some(&expired), false),
            (Some(&offline), false),
            (Some(&disabled), false),
        ] {
            for ticket in [false, true] {
                let expected_ready = if was_limited {
                    RecoveredSinceLastSession {
                        previous_window: "5h".into(),
                    }
                } else {
                    StartupProviderState::Ready
                };
                let expected_limited = if was_limited {
                    StillRateLimited {
                        window: "1w".into(),
                        remaining_secs: None,
                        has_reset_ticket: ticket,
                    }
                } else {
                    NewlyRateLimited {
                        window: "1w".into(),
                        remaining_secs: None,
                    }
                };
                for (current, expected) in [
                    (&ready, expected_ready),
                    (&current_limit, expected_limited),
                    (
                        &expired,
                        NeedsAttention("Auth expired: session expired".into()),
                    ),
                    (
                        &offline,
                        NeedsAttention("Offline: connection refused".into()),
                    ),
                    (&disabled, NeedsAttention("Disabled".into())),
                ] {
                    assert_eq!(
                        compute_startup_diff(previous, current, ticket),
                        expected,
                        "previous={previous:?}, current={current:?}, ticket={ticket}",
                    );
                }
            }
        }
        assert_eq!(
            compute_startup_diff(None, &limited, false),
            NewlyRateLimited {
                window: "5h".into(),
                remaining_secs: Some(3600)
            }
        );
    }

    #[test]
    fn round_trips_all_provider_statuses_and_replaces_saved_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("runtime/last_session_providers.json");
        let empty = LastSessionSnapshot::load(&path).unwrap();
        assert_eq!(empty.captured_at_unix, 0);
        assert!(empty.statuses.is_empty());

        let snapshot = LastSessionSnapshot {
            captured_at_unix: 1_690_000_000,
            statuses: ["ready", "limited", "expired", "offline", "disabled"]
                .into_iter()
                .map(str::to_owned)
                .zip(statuses())
                .collect(),
        };
        snapshot.save(&path).unwrap();
        let loaded = LastSessionSnapshot::load(&path).unwrap();
        assert_eq!(loaded.captured_at_unix, snapshot.captured_at_unix);
        assert_eq!(loaded.statuses, snapshot.statuses);

        empty.save(&path).unwrap();
        assert!(LastSessionSnapshot::load(&path)
            .unwrap()
            .statuses
            .is_empty());
        std::fs::write(&path, "bad json").unwrap();
        assert!(matches!(
            LastSessionSnapshot::load(&path),
            Err(MehError::Config(_))
        ));
    }
}
