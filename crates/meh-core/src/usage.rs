use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Quota window granularity tracked across providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindowKind {
    Session5h,
    Weekly1w,
    Monthly1m,
    Cooldown2h,
    Rpm,
    Tpm,
    Custom,
}

impl QuotaWindowKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Session5h => "5h Window",
            Self::Weekly1w => "1w Weekly",
            Self::Monthly1m => "1m Monthly",
            Self::Cooldown2h => "2h Cooldown",
            Self::Rpm => "RPM",
            Self::Tpm => "TPM",
            Self::Custom => "Custom",
        }
    }
}

/// Single quota meter reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub kind: QuotaWindowKind,
    pub label: String,
    pub used_percent: f32,
    pub remaining_secs: Option<u64>,
    pub reset_at_unix: Option<i64>,
}

/// Provider reset ticket (e.g. Claude promo reset, ChatGPT banked/instant reset, Grok ticket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetTicket {
    pub id: String,
    pub label: String,
    pub remaining_count: Option<u32>,
    pub eligible: bool,
    pub note: Option<String>,
}

/// Unified quota snapshot for one provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub provider_id: String,
    pub captured_at_unix: i64,
    pub windows: Vec<QuotaWindow>,
    pub reset_tickets: Vec<ResetTicket>,
    pub source_note: Option<String>,
}

/// Category of reset or recovery event shown in `/usage` reset logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetEventKind {
    /// User triggered a manual/banked reset ticket.
    ManualTicket,
    /// Standard 5-hour session window expired.
    Scheduled5h,
    /// Standard 1-week window expired.
    Scheduled1w,
    /// Standard 1-month billing cycle expired.
    Scheduled1m,
    /// Unexpected or early provider-side reset detected mid-session or on startup.
    SpecialDetected,
}

impl ResetEventKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ManualTicket => "Manual Ticket",
            Self::Scheduled5h => "5h Reset",
            Self::Scheduled1w => "1w Reset",
            Self::Scheduled1m => "1m Reset",
            Self::SpecialDetected => "Special / Detected",
        }
    }
}

/// Persistent reset/recovery log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetEvent {
    pub id: Uuid,
    pub provider_id: String,
    pub kind: ResetEventKind,
    pub window_label: String,
    pub note: String,
    pub occurred_at_unix: i64,
}

impl ResetEvent {
    pub fn new(
        provider_id: impl Into<String>,
        kind: ResetEventKind,
        window_label: impl Into<String>,
        note: impl Into<String>,
        occurred_at_unix: i64,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            provider_id: provider_id.into(),
            kind,
            window_label: window_label.into(),
            note: note.into(),
            occurred_at_unix,
        }
    }
}
