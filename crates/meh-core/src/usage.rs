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

/// A compact duration with at most two significant units.
pub fn format_duration_compact(secs: u64) -> String {
    let units = [(86400, "d"), (3600, "h"), (60, "m"), (1, "s")];
    let Some(i) = units.iter().position(|(size, _)| secs >= *size) else {
        return "0s".into();
    };
    let (size, suffix) = units[i];
    let mut out = format!("{}{suffix}", secs / size);
    if let Some((minor, suffix)) = units.get(i + 1) {
        let value = secs % size / minor;
        if value > 0 {
            out.push_str(&format!(" {value}{suffix}"));
        }
    }
    out
}

/// Display a live reset estimate in the supplied UTC offset.
pub fn format_reset_eta(reset_at_unix: i64, now_unix: i64, utc_offset_secs: i32) -> String {
    if reset_at_unix <= now_unix {
        return "resetting…".into();
    }
    let remaining = reset_at_unix.saturating_sub(now_unix) as u64;
    let local = reset_at_unix.saturating_add(i64::from(utc_offset_secs));
    let days = local.div_euclid(86400);
    let seconds = local.rem_euclid(86400);
    let clock = format!("{:02}:{:02}", seconds / 3600, seconds % 3600 / 60);
    let eta = format_duration_compact(remaining);
    if remaining < 86400 {
        return format!("{eta} · {clock}");
    }
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let name = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(month - 1) as usize];
    format!("{eta} · {name} {day:02} {clock}")
}

/// Recompute remaining time from the absolute deadline when available.
pub fn window_remaining_secs(window: &QuotaWindow, now_unix: i64) -> Option<u64> {
    window
        .reset_at_unix
        .map(|at| at.saturating_sub(now_unix).max(0) as u64)
        .or(window.remaining_secs)
}

/// Visual severity of a quota reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSeverity {
    Ok,
    Warn,
    Critical,
}

/// Classify used quota by percentage.
pub fn usage_severity(used_percent: f32) -> UsageSeverity {
    if used_percent >= 90.0 {
        UsageSeverity::Critical
    } else if used_percent >= 65.0 {
        UsageSeverity::Warn
    } else {
        UsageSeverity::Ok
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;
    #[test]
    fn durations_and_dates() {
        assert_eq!(format_duration_compact(45), "45s");
        assert_eq!(format_duration_compact(8340), "2h 19m");
        assert_eq!(format_duration_compact(525600), "6d 2h");
        assert_eq!(format_reset_eta(0, 0, 0), "resetting…");
        assert_eq!(format_reset_eta(86400, 0, -18000), "1d · Jan 01 19:00");
        assert_eq!(format_duration_compact(720), "12m");
        assert_eq!(format_duration_compact(10800), "3h");
        assert_eq!(format_duration_compact(0), "0s");
        // 2026-01-01T00:00:00Z seen from UTC-1 is still Dec 31 of the previous year.
        let new_year = 1_767_225_600;
        assert_eq!(
            format_reset_eta(new_year, new_year - 3 * 86400, -3600),
            "3d · Dec 31 23:00"
        );
        // Under 24h shows only the local clock; +09:00 rolls the hour forward.
        assert_eq!(
            format_reset_eta(
                new_year + 5 * 3600 + 30 * 60,
                new_year + 3 * 3600 + 11 * 60,
                9 * 3600
            ),
            "2h 19m · 14:30"
        );
        assert_eq!(format_reset_eta(5, 10, 0), "resetting…");
        assert_eq!(usage_severity(65.0), UsageSeverity::Warn);
        assert_eq!(usage_severity(90.0), UsageSeverity::Critical);
        let w = QuotaWindow {
            kind: QuotaWindowKind::Custom,
            label: String::new(),
            used_percent: 0.0,
            remaining_secs: Some(50),
            reset_at_unix: Some(10),
        };
        assert_eq!(window_remaining_secs(&w, 12), Some(0));
    }
}
