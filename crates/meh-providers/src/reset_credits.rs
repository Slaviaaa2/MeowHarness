//! Usage polling and reset-credit redemption for Claude (`cedar_ember`) and
//! Codex / ChatGPT (`wham`), modeled on T3 Code's reset-credit coordinator.
//!
//! These endpoints are unofficial and may change. Access tokens are only ever
//! sent in the `Authorization` header and never appear in errors or logs.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use meh_core::{MehError, QuotaWindow, QuotaWindowKind, ResetTicket, Result, UsageSnapshot};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use uuid::Uuid;

const CLAUDE_API_BASE: &str = "https://api.anthropic.com";
const CLAUDE_OAUTH_BETA: &str = "oauth-2025-04-20";
const CLAUDE_USER_AGENT: &str = "claude-cli/2.1.273 (external, cli)";
const CODEX_API_BASE: &str = "https://chatgpt.com/backend-api/wham";

/// A provider's interpretation of a redemption attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetCreditOutcome {
    Reset,
    NothingToReset,
    AlreadyRedeemed,
    NoCredit,
    SignedOut,
    RateLimited,
    CoolingDown,
    MalformedCredit,
    RequestFailed,
    Unconfirmed,
}

impl ResetCreditOutcome {
    fn settled(self) -> bool {
        !matches!(self, Self::RequestFailed | Self::Unconfirmed)
    }
}

#[derive(Default)]
struct AccountState {
    pending: HashMap<String, String>,
}

/// Serializes redemption attempts per account and retains unconfirmed request IDs.
#[derive(Clone, Default)]
pub struct ResetCreditCoordinator {
    accounts: Arc<Mutex<HashMap<String, Arc<Mutex<AccountState>>>>>,
}

impl ResetCreditCoordinator {
    /// An isolated coordinator with no pending requests.
    pub fn new() -> Self {
        Self::default()
    }

    /// The process-wide coordinator used by the usage clients, so pending request
    /// IDs survive adapters being rebuilt.
    pub fn shared() -> Self {
        static SHARED: OnceLock<ResetCreditCoordinator> = OnceLock::new();
        SHARED.get_or_init(Self::default).clone()
    }

    /// The request ID retained for an unconfirmed redemption, if any. This waits
    /// for the account lock, so it must not be called from inside `redeem`.
    pub fn pending_request_id(&self, account: &str, credit: &str) -> Option<String> {
        let state = self
            .accounts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account)
            .cloned()?;
        let state = state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending.get(credit).cloned()
    }

    /// Run a redemption while holding the account lock. A supplied ID is used only
    /// when no request is already pending for this credit.
    pub fn redeem<F>(
        &self,
        account: &str,
        credit: &str,
        request_id: Option<&str>,
        attempt: F,
    ) -> ResetCreditOutcome
    where
        F: FnOnce(&str) -> ResetCreditOutcome,
    {
        let state = {
            let mut accounts = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
            accounts.entry(account.to_owned()).or_default().clone()
        };
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        let id = state.pending.entry(credit.to_owned()).or_insert_with(|| {
            request_id
                .map(str::to_owned)
                .unwrap_or_else(|| Uuid::new_v4().to_string())
        });
        let outcome = attempt(id);
        if outcome.settled() {
            state.pending.remove(credit);
        }
        outcome
    }
}

/// Derive a stable UUID-shaped request ID from an account and credit.
pub fn deterministic_request_id(account_key: &str, credit_id: &str) -> String {
    let digest = Sha256::digest(format!("{account_key}:{credit_id}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

/// Client for Claude's OAuth usage and `cedar_ember` reset-grant endpoints, using
/// the login that the Claude CLI stores on disk.
pub struct ClaudeUsageClient {
    api_base: String,
    config_dir: Option<PathBuf>,
    explicit_config_dir: bool,
    account_config_path: Option<PathBuf>,
    client: reqwest::blocking::Client,
    coordinator: ResetCreditCoordinator,
}

impl Default for ClaudeUsageClient {
    fn default() -> Self {
        let env_dir = env_path("CLAUDE_CONFIG_DIR");
        Self {
            api_base: CLAUDE_API_BASE.into(),
            config_dir: env_dir
                .clone()
                .or_else(|| home_dir().map(|home| home.join(".claude"))),
            explicit_config_dir: false,
            account_config_path: env_dir
                .or_else(home_dir)
                .map(|dir| dir.join(".claude.json")),
            client: http_client(),
            coordinator: ResetCreditCoordinator::shared(),
        }
    }
}

impl ClaudeUsageClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_api_base(mut self, base: impl Into<String>) -> Self {
        self.api_base = base.into().trim_end_matches('/').into();
        self
    }

    /// Read `.credentials.json` from this directory.
    pub fn with_config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_dir = Some(dir.into());
        self.explicit_config_dir = true;
        self
    }

    /// Read the organization ID from this `.claude.json` file.
    pub fn with_account_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.account_config_path = Some(path.into());
        self
    }

    fn access_token(&self, provider: &str) -> Result<String> {
        if cfg!(target_os = "macos") && !self.explicit_config_dir {
            return Err(unavailable(
                provider,
                "Claude usage is unavailable on macOS: the Claude CLI keeps its login in the Keychain, which cannot be read as a file",
            ));
        }
        let path = self
            .config_dir
            .as_ref()
            .map(|dir| dir.join(".credentials.json"));
        let value = read_json(provider, path, "Claude sign-in required")?;
        value["claudeAiOauth"]["accessToken"]
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| unavailable(provider, "Claude sign-in required"))
    }

    fn organization(&self, provider: &str) -> Result<String> {
        const MISSING: &str = "Claude organization is unknown; sign in with the Claude CLI";
        let value = read_json(provider, self.account_config_path.clone(), MISSING)?;
        value["oauthAccount"]["organizationUuid"]
            .as_str()
            // The value becomes a URL path segment.
            .filter(|org| {
                !org.is_empty() && org.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .map(str::to_owned)
            .ok_or_else(|| unavailable(provider, MISSING))
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
    ) -> reqwest::blocking::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.api_base))
            .bearer_auth(token)
            .header("anthropic-beta", CLAUDE_OAUTH_BETA)
            .header(reqwest::header::USER_AGENT, CLAUDE_USER_AGENT)
    }

    /// Fetch the 5-hour and weekly windows plus any redeemable reset grants.
    pub fn fetch_usage(&self, provider_id: &str) -> Result<UsageSnapshot> {
        let token = self.access_token(provider_id)?;
        let response = self
            .request(
                reqwest::Method::GET,
                "/api/oauth/usage?cedar_ember=1&skip_spend=1",
                &token,
            )
            .send()
            .map_err(|_| unavailable(provider_id, "usage request failed"))?;
        check_status(provider_id, response.status())?;
        let value: serde_json::Value = response
            .json()
            .map_err(|_| unavailable(provider_id, "invalid usage response"))?;
        let now = unix_now();
        let windows = [
            ("five_hour", QuotaWindowKind::Session5h),
            ("seven_day", QuotaWindowKind::Weekly1w),
        ]
        .into_iter()
        .filter_map(|(key, kind)| {
            let used = value[key]["utilization"].as_f64()?;
            let reset = value[key]["resets_at"].as_str().and_then(parse_time);
            Some(window(kind, used, reset, now))
        })
        .collect();
        Ok(UsageSnapshot {
            provider_id: provider_id.into(),
            captured_at_unix: now,
            windows,
            reset_tickets: claude_tickets(&value["cedar_ember"], now),
            source_note: None,
        })
    }

    /// Redeem one reset grant. The request ID is reused until the server gives a
    /// definite answer, so retrying an unconfirmed attempt cannot spend twice.
    pub fn consume(&self, provider_id: &str, grant_id: &str) -> Result<()> {
        if !valid_grant_id(grant_id) {
            return outcome_result(provider_id, ResetCreditOutcome::MalformedCredit);
        }
        let token = self.access_token(provider_id)?;
        let org = self.organization(provider_id)?;
        let path = format!("/api/organizations/{org}/reset_rate_limits");
        let outcome = self.coordinator.redeem(&org, grant_id, None, |request_id| {
            if Uuid::parse_str(request_id).is_err() {
                return ResetCreditOutcome::MalformedCredit;
            }
            let body = serde_json::json!({
                "program": "cedar_ember",
                "grant_id": grant_id,
                "request_id": request_id,
            });
            redemption_outcome(
                self.request(reqwest::Method::POST, &path, &token)
                    .json(&body),
                "result",
                |result| match result {
                    "reset" => ResetCreditOutcome::Reset,
                    "not_limited" => ResetCreditOutcome::NothingToReset,
                    "already_used" => ResetCreditOutcome::AlreadyRedeemed,
                    "ineligible" => ResetCreditOutcome::NoCredit,
                    "cooldown" => ResetCreditOutcome::CoolingDown,
                    _ => ResetCreditOutcome::Unconfirmed,
                },
            )
        });
        outcome_result(provider_id, outcome)
    }
}

fn valid_grant_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn claude_grant_label(grant: &serde_json::Value) -> &'static str {
    if grant["gives_back_weekly"] == true {
        return "Fable reset";
    }
    let clears = |key: &str| {
        grant["clears"]
            .as_array()
            .is_some_and(|all| all.iter().any(|value| value == key))
    };
    match grant["type"].as_str() {
        Some("session") => "5-hour reset",
        Some("weekly") => "Weekly reset",
        Some("full") => "Full reset",
        _ => match (clears("five_hour"), clears("seven_day")) {
            (true, true) => "Full reset",
            (true, false) => "5-hour reset",
            (false, true) => "Weekly reset",
            (false, false) => "Usage reset",
        },
    }
}

/// One ticket per kind of grant; its ID is the grant that will be redeemed next.
fn claude_tickets(block: &serde_json::Value, now: i64) -> Vec<ResetTicket> {
    if block["eligible"] != true {
        return Vec::new();
    }
    let mut grants: Vec<_> = block["grants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|grant| {
            let ends = &grant["ends_at"];
            grant["id"].as_str().is_some_and(valid_grant_id)
                && grant["paused"] != true
                && grant["usable_now"] == true
                && grant["resets_left"].as_u64().is_some_and(|n| n > 0)
                && (ends.is_null() || ends.as_str().and_then(parse_time).is_some_and(|t| t > now))
        })
        .collect();
    // Prefer the server's suggested grant within its group (stable otherwise).
    let next = block["next_grant_id"].as_str();
    grants.sort_by_key(|grant| grant["id"].as_str() != next);

    let mut tickets: Vec<ResetTicket> = Vec::new();
    for grant in grants {
        let label = claude_grant_label(grant);
        let left = u32::try_from(grant["resets_left"].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
        if let Some(ticket) = tickets.iter_mut().find(|t| t.label == label) {
            ticket.remaining_count = ticket.remaining_count.map(|n| n.saturating_add(left));
            continue;
        }
        let description = grant["description"].as_str().filter(|d| !d.is_empty());
        let expiry = grant["ends_at"].as_str().map(|at| format!("Expires {at}"));
        let note: Vec<_> = description
            .map(str::to_owned)
            .into_iter()
            .chain(expiry)
            .collect();
        tickets.push(ResetTicket {
            id: grant["id"].as_str().unwrap_or_default().into(),
            label: label.into(),
            remaining_count: Some(left),
            eligible: true,
            note: (!note.is_empty()).then(|| note.join(" · ")),
        });
    }
    tickets
}

/// Client for ChatGPT's Codex usage and reset-credit endpoints.
pub struct CodexUsageClient {
    api_base: String,
    client: reqwest::blocking::Client,
    coordinator: ResetCreditCoordinator,
}

impl Default for CodexUsageClient {
    fn default() -> Self {
        Self {
            api_base: CODEX_API_BASE.into(),
            client: http_client(),
            coordinator: ResetCreditCoordinator::shared(),
        }
    }
}

impl CodexUsageClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_api_base(mut self, base: impl Into<String>) -> Self {
        self.api_base = base.into().trim_end_matches('/').into();
        self
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        token: &str,
        account: Option<&str>,
    ) -> reqwest::blocking::RequestBuilder {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.api_base))
            .bearer_auth(token)
            .header("OpenAI-Beta", "codex-1")
            .header("Originator", "Codex Desktop");
        if let Some(account) = account {
            request = request.header("Chatgpt-Account-Id", account);
        }
        request
    }

    /// Fetch rate-limit windows and, best-effort, the available reset credits.
    pub fn fetch_usage(
        &self,
        provider: &str,
        token: &str,
        account: Option<&str>,
        now: i64,
    ) -> Result<UsageSnapshot> {
        let response = self
            .request(reqwest::Method::GET, "/usage", token, account)
            .send()
            .map_err(|_| unavailable(provider, "usage request failed"))?;
        check_status(provider, response.status())?;
        let value: serde_json::Value = response
            .json()
            .map_err(|_| unavailable(provider, "invalid usage response"))?;
        let mut windows = Vec::new();
        for (key, mut kind) in [
            ("primary_window", QuotaWindowKind::Session5h),
            ("secondary_window", QuotaWindowKind::Weekly1w),
        ] {
            let w = &value["rate_limit"][key];
            let Some(used) = w["used_percent"].as_f64() else {
                continue;
            };
            if key == "primary_window"
                && (matches!(value["plan_type"].as_str(), Some("free" | "go"))
                    || w["limit_window_seconds"].as_u64().unwrap_or(0) >= 30 * 86400)
            {
                kind = QuotaWindowKind::Monthly1m;
            }
            let reset = w["reset_at"].as_i64().or_else(|| {
                w["reset_after_seconds"]
                    .as_i64()
                    .map(|n| now.saturating_add(n))
            });
            windows.push(window(kind, used, reset, now));
        }
        let credits = self
            .request(
                reqwest::Method::GET,
                "/rate-limit-reset-credits",
                token,
                account,
            )
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| r.json::<serde_json::Value>().ok());
        let (reset_tickets, source_note) = match credits {
            Some(credits) => (codex_tickets(&credits, now), None),
            None => (Vec::new(), Some("Reset credits unavailable".into())),
        };
        Ok(UsageSnapshot {
            provider_id: provider.into(),
            captured_at_unix: now,
            windows,
            reset_tickets,
            source_note,
        })
    }

    /// Redeem one credit with a request ID that is stable across restarts.
    pub fn consume(
        &self,
        provider: &str,
        token: &str,
        account: Option<&str>,
        credit: &str,
    ) -> Result<()> {
        if credit.is_empty() {
            return outcome_result(provider, ResetCreditOutcome::MalformedCredit);
        }
        let key = account_key(token, account);
        let id = deterministic_request_id(&key, credit);
        let outcome = self.coordinator.redeem(&key, credit, Some(&id), |id| {
            let body = serde_json::json!({"credit_id": credit, "redeem_request_id": id});
            redemption_outcome(
                self.request(
                    reqwest::Method::POST,
                    "/rate-limit-reset-credits/consume",
                    token,
                    account,
                )
                .json(&body),
                "code",
                |code| match code {
                    "reset" => ResetCreditOutcome::Reset,
                    "already_redeemed" => ResetCreditOutcome::AlreadyRedeemed,
                    "nothing_to_reset" => ResetCreditOutcome::NothingToReset,
                    "no_credit" => ResetCreditOutcome::NoCredit,
                    _ => ResetCreditOutcome::Unconfirmed,
                },
            )
        });
        outcome_result(provider, outcome)
    }
}

/// Available credits, earliest expiry first; credits without an expiry go last.
fn codex_tickets(value: &serde_json::Value, now: i64) -> Vec<ResetTicket> {
    let mut available: Vec<_> = value["credits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|credit| {
            if credit["reset_type"] != "codex_rate_limits" || credit["status"] != "available" {
                return None;
            }
            let id = credit["id"].as_str().filter(|id| !id.is_empty())?;
            let expiry = &credit["expires_at"];
            if expiry.is_null() {
                return Some((i64::MAX, id, None));
            }
            let timestamp = expiry
                .as_i64()
                .or_else(|| expiry.as_str().and_then(parse_time))
                .filter(|t| *t > now)?;
            let shown = expiry
                .as_str()
                .map_or_else(|| timestamp.to_string(), str::to_owned);
            Some((timestamp, id, Some(shown)))
        })
        .collect();
    available.sort_by_key(|credit| credit.0);
    let count = u32::try_from(available.len()).unwrap_or(u32::MAX);
    available
        .into_iter()
        .map(|(_, id, expiry)| ResetTicket {
            id: id.into(),
            label: "Codex Reset Credit".into(),
            remaining_count: Some(count),
            eligible: true,
            note: expiry.map(|at| format!("Expires {at}")),
        })
        .collect()
}

/// Decode (without verifying) a JWT payload, for non-secret account metadata.
fn jwt_claims(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

/// The ChatGPT account ID carried by an OAuth access token, if present.
pub(crate) fn chatgpt_account_id(token: &str) -> Option<String> {
    jwt_claims(token)?["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .map(str::to_owned)
}

/// Identify a login for locking and request IDs. Prefer values that survive an
/// access-token refresh; the token itself is only hashed as a last resort.
fn account_key(token: &str, account: Option<&str>) -> String {
    account
        .map(str::to_owned)
        .or_else(|| jwt_claims(token)?["sub"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{:x}", Sha256::digest(token.as_bytes())))
}

/// A confirmed reset must be reported (and logged by the caller) even when the
/// follow-up usage probe fails.
pub(crate) fn snapshot_after_reset(provider: &str, probe: Result<UsageSnapshot>) -> UsageSnapshot {
    probe.unwrap_or_else(|_| UsageSnapshot {
        provider_id: provider.into(),
        captured_at_unix: unix_now(),
        windows: Vec::new(),
        reset_tickets: Vec::new(),
        source_note: Some("Reset succeeded, but usage could not be refreshed".into()),
    })
}

pub(crate) fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    env_path("HOME").or_else(|| env_path("USERPROFILE"))
}

fn http_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        // Never forward credentials or account headers to another location.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .expect("HTTP client")
}

fn read_json(provider: &str, path: Option<PathBuf>, missing: &str) -> Result<serde_json::Value> {
    let bytes = path
        .and_then(|path| std::fs::read(path).ok())
        .ok_or_else(|| unavailable(provider, missing))?;
    // Parse errors are discarded: they could quote secret file contents.
    serde_json::from_slice(&bytes).map_err(|_| unavailable(provider, missing))
}

fn unix_now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn parse_time(s: &str) -> Option<i64> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp())
}

fn window(kind: QuotaWindowKind, used: f64, reset: Option<i64>, now: i64) -> QuotaWindow {
    QuotaWindow {
        kind,
        label: kind.label().into(),
        used_percent: used as f32,
        remaining_secs: reset.map(|n| n.saturating_sub(now).max(0) as u64),
        reset_at_unix: reset,
    }
}

fn unavailable(provider: &str, message: &str) -> MehError {
    MehError::ProviderUnavailable {
        provider: provider.into(),
        message: message.into(),
    }
}

fn rate_limited(provider: &str, message: &str) -> MehError {
    MehError::RateLimited {
        provider: provider.into(),
        retry_after_secs: None,
        message: message.into(),
    }
}

fn check_status(provider: &str, status: reqwest::StatusCode) -> Result<()> {
    match status.as_u16() {
        200..=299 => Ok(()),
        429 => Err(rate_limited(provider, "usage request rate limited")),
        401 | 403 => Err(unavailable(provider, "signed out; sign in again")),
        _ => Err(unavailable(provider, "usage request failed")),
    }
}

/// Send a redemption and classify the reply, reading the verdict from `field`.
fn redemption_outcome(
    request: reqwest::blocking::RequestBuilder,
    field: &str,
    classify: impl FnOnce(&str) -> ResetCreditOutcome,
) -> ResetCreditOutcome {
    let Ok(response) = request.send() else {
        return ResetCreditOutcome::RequestFailed;
    };
    match response.status().as_u16() {
        401 | 403 => ResetCreditOutcome::SignedOut,
        429 => ResetCreditOutcome::RateLimited,
        200..=299 => response
            .json::<serde_json::Value>()
            .ok()
            .and_then(|value| value[field].as_str().map(classify))
            .unwrap_or(ResetCreditOutcome::Unconfirmed),
        _ => ResetCreditOutcome::Unconfirmed,
    }
}

fn outcome_result(provider: &str, outcome: ResetCreditOutcome) -> Result<()> {
    use ResetCreditOutcome as Outcome;
    let message = match outcome {
        Outcome::Reset => return Ok(()),
        Outcome::RateLimited => return Err(rate_limited(provider, "reset request rate limited")),
        Outcome::NothingToReset => "nothing to reset; no reset credit was used",
        Outcome::AlreadyRedeemed => "reset credit was already redeemed",
        Outcome::NoCredit => "no eligible reset credit",
        Outcome::SignedOut => "signed out; sign in again",
        Outcome::CoolingDown => "reset is cooling down; try again later",
        Outcome::MalformedCredit => "malformed reset credit ID",
        Outcome::RequestFailed => "reset request failed; check usage before retrying",
        Outcome::Unconfirmed => "reset was not confirmed; check usage before retrying",
    };
    Err(unavailable(provider, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClaudeCliAdapter, CodexCliAdapter, UsageTracker};
    use serde_json::{json, Value};
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const FUTURE: &str = "2999-01-01T00:00:00Z";
    const PAST: &str = "2000-01-01T00:00:00Z";

    /// A scripted mock reply: a JSON response, or closing without answering.
    enum Reply {
        Json(u16, Value),
        Drop,
    }
    fn ok(body: Value) -> Reply {
        Reply::Json(200, body)
    }

    struct Recorded {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: String,
    }
    impl Recorded {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
        fn json(&self) -> Value {
            serde_json::from_str(&self.body).unwrap()
        }
    }

    struct MockServer {
        base: String,
        requests: Arc<Mutex<Vec<Recorded>>>,
        stop: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
    }
    impl MockServer {
        fn start(replies: Vec<Reply>) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (seen, stopping) = (requests.clone(), stop.clone());
            let worker = std::thread::spawn(move || {
                let mut replies = replies.into_iter();
                while !stopping.load(Ordering::SeqCst) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    seen.lock().unwrap().push(read_request(&mut stream));
                    match replies.next() {
                        Some(Reply::Json(status, body)) => respond(&mut stream, status, &body),
                        Some(Reply::Drop) => {}
                        None => respond(&mut stream, 500, &json!({"error": "unscripted"})),
                    }
                }
            });
            Self {
                base,
                requests,
                stop,
                worker: Some(worker),
            }
        }
        fn shutdown(&mut self) -> std::thread::Result<()> {
            self.stop.store(true, Ordering::SeqCst);
            self.worker.take().map_or(Ok(()), |worker| worker.join())
        }
        /// Stop the server and return everything it received.
        fn finish(mut self) -> Vec<Recorded> {
            self.shutdown().unwrap();
            std::mem::take(&mut *self.requests.lock().unwrap())
        }
    }
    impl Drop for MockServer {
        fn drop(&mut self) {
            let _ = self.shutdown();
        }
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Recorded {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..end]).into_owned();
                let mut lines = head.lines();
                let mut start = lines.next().unwrap().split_whitespace();
                let method = start.next().unwrap().to_owned();
                let path = start.next().unwrap().to_owned();
                let headers: HashMap<String, String> = lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
                    .collect();
                let length: usize = headers
                    .get("content-length")
                    .map_or(0, |v| v.parse().unwrap());
                if raw.len() >= end + 4 + length {
                    return Recorded {
                        method,
                        path,
                        headers,
                        body: String::from_utf8(raw[end + 4..end + 4 + length].to_vec()).unwrap(),
                    };
                }
            }
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "client closed mid-request");
            raw.extend_from_slice(&buf[..n]);
        }
    }

    fn respond(stream: &mut std::net::TcpStream, status: u16, body: &Value) {
        let body = body.to_string();
        write!(
            stream,
            "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("meh-reset-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn write(&self, name: &str, value: &Value) {
            std::fs::write(self.0.join(name), value.to_string()).unwrap();
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A signed-in Claude config directory with a unique organization, which keeps
    /// tests independent although they share the process-wide coordinator.
    struct ClaudeHome {
        dir: TempDir,
        org: String,
    }
    impl ClaudeHome {
        fn new() -> Self {
            let dir = TempDir::new();
            let org = Uuid::new_v4().to_string();
            dir.write(
                ".credentials.json",
                &json!({"claudeAiOauth": {"accessToken": "claude-secret"}}),
            );
            dir.write(
                ".claude.json",
                &json!({"oauthAccount": {"organizationUuid": org}}),
            );
            Self { dir, org }
        }
        fn client(&self, server: &MockServer) -> ClaudeUsageClient {
            ClaudeUsageClient::new()
                .with_api_base(format!("{}/", server.base))
                .with_config_dir(&self.dir.0)
                .with_account_config_path(self.dir.0.join(".claude.json"))
        }
    }

    fn config(id: &str, kind: meh_core::ProviderKind) -> meh_core::ProviderConfig {
        meh_core::ProviderConfig {
            id: id.into(),
            display_name: id.into(),
            kind,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::CliSession,
            reset_ticket_supported: true,
        }
    }

    fn grant(id: &str, kind: Option<&str>, left: u32) -> Value {
        json!({"id": id, "type": kind, "resets_left": left, "usable_now": true, "paused": false})
    }
    fn with(mut value: Value, key: &str, field: Value) -> Value {
        value[key] = field;
        value
    }

    fn fake_jwt(claims: Value) -> String {
        format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    fn error_text<T: std::fmt::Debug>(result: Result<T>) -> String {
        result.unwrap_err().to_string()
    }

    #[test]
    fn claude_fetch_parses_windows_and_groups_grants() {
        let grants = json!([
            with(
                with(
                    grant("session-a", Some("session"), 2),
                    "description",
                    json!("Promo")
                ),
                "ends_at",
                json!(FUTURE)
            ),
            // No type: inferred from `clears`, joining the 5-hour group.
            with(grant("session-b", None, 1), "clears", json!(["five_hour"])),
            grant("weekly-a", Some("weekly"), 1),
            with(
                grant("full-a", None, 1),
                "clears",
                json!(["five_hour", "seven_day"])
            ),
            grant("full-b", Some("full"), 3),
            with(
                grant("fable-a", Some("full"), 1),
                "gives_back_weekly",
                json!(true)
            ),
            with(grant("paused", Some("session"), 9), "paused", json!(true)),
            with(
                grant("unusable", Some("session"), 9),
                "usable_now",
                json!(false)
            ),
            with(grant("expired", Some("session"), 9), "ends_at", json!(PAST)),
            grant("Bad ID!", Some("session"), 9),
            grant(&"x".repeat(41), Some("session"), 9),
            grant("empty", Some("session"), 0),
        ]);
        let server = MockServer::start(vec![
            ok(json!({
                "five_hour": {"utilization": 42.5, "resets_at": FUTURE},
                "seven_day": {"utilization": 7.0, "resets_at": null},
                "cedar_ember": {"eligible": true, "grants": grants, "next_grant_id": "full-b"},
            })),
            ok(json!({
                "cedar_ember": {"eligible": false, "grants": [grant("a", Some("full"), 1)]},
            })),
        ]);
        let home = ClaudeHome::new();
        let client = home.client(&server);
        let usage = client.fetch_usage("claude").unwrap();

        assert_eq!(usage.provider_id, "claude");
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].kind, QuotaWindowKind::Session5h);
        assert_eq!(usage.windows[0].used_percent, 42.5);
        assert_eq!(usage.windows[0].reset_at_unix, parse_time(FUTURE));
        assert!(usage.windows[0].remaining_secs.unwrap() > 0);
        assert_eq!(usage.windows[1].kind, QuotaWindowKind::Weekly1w);
        assert_eq!(usage.windows[1].used_percent, 7.0);
        assert_eq!(usage.windows[1].reset_at_unix, None);

        let tickets: Vec<_> = usage
            .reset_tickets
            .iter()
            .map(|t| (t.label.as_str(), t.id.as_str(), t.remaining_count.unwrap()))
            .collect();
        assert_eq!(
            tickets,
            vec![
                // `next_grant_id` leads its group.
                ("Full reset", "full-b", 4),
                ("5-hour reset", "session-a", 3),
                ("Weekly reset", "weekly-a", 1),
                ("Fable reset", "fable-a", 1),
            ]
        );
        assert!(usage.reset_tickets.iter().all(|t| t.eligible));
        assert_eq!(
            usage.reset_tickets[1].note.as_deref(),
            Some("Promo · Expires 2999-01-01T00:00:00Z")
        );
        assert_eq!(usage.reset_tickets[0].note, None);

        let ineligible = client.fetch_usage("claude").unwrap();
        assert!(ineligible.windows.is_empty() && ineligible.reset_tickets.is_empty());

        let requests = server.finish();
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].path,
            "/api/oauth/usage?cedar_ember=1&skip_spend=1"
        );
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer claude-secret")
        );
        assert_eq!(
            requests[0].header("anthropic-beta"),
            Some(CLAUDE_OAUTH_BETA)
        );
        assert_eq!(requests[0].header("user-agent"), Some(CLAUDE_USER_AGENT));
    }

    #[test]
    fn claude_adapter_reset_returns_reprobed_snapshot() {
        let server = MockServer::start(vec![
            ok(json!({"result": "reset"})),
            ok(json!({"five_hour": {"utilization": 0.0, "resets_at": null}})),
        ]);
        let home = ClaudeHome::new();
        let adapter = ClaudeCliAdapter::new(config("claude", meh_core::ProviderKind::ClaudeCli))
            .with_usage_client(home.client(&server));
        let usage = adapter.use_reset_ticket("grant_1").unwrap();
        assert_eq!(usage.windows[0].used_percent, 0.0);

        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].path,
            format!("/api/organizations/{}/reset_rate_limits", home.org)
        );
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer claude-secret")
        );
        assert_eq!(
            requests[0].header("anthropic-beta"),
            Some(CLAUDE_OAUTH_BETA)
        );
        assert_eq!(requests[0].header("user-agent"), Some(CLAUDE_USER_AGENT));
        let body = requests[0].json();
        assert_eq!(body["program"], "cedar_ember");
        assert_eq!(body["grant_id"], "grant_1");
        assert!(Uuid::parse_str(body["request_id"].as_str().unwrap()).is_ok());
        assert_eq!(requests[1].method, "GET");
    }

    #[test]
    fn claude_reuses_request_id_until_a_settled_answer() {
        let server = MockServer::start(vec![
            ok(json!({"result": "unavailable"})),
            Reply::Drop,
            Reply::Json(500, json!({})),
            ok(json!({"result": "cooldown"})),
            ok(json!({"result": "reset"})),
        ]);
        let home = ClaudeHome::new();
        let coordinator = ResetCreditCoordinator::shared();
        let attempt = || home.client(&server).consume("claude", "grant_1");

        assert!(error_text(attempt()).contains("not confirmed"));
        let pending = coordinator
            .pending_request_id(&home.org, "grant_1")
            .unwrap();
        assert!(error_text(attempt()).contains("request failed"));
        assert!(error_text(attempt()).contains("not confirmed"));
        assert_eq!(
            coordinator.pending_request_id(&home.org, "grant_1"),
            Some(pending.clone())
        );
        assert!(error_text(attempt()).contains("cooling down"));
        assert_eq!(coordinator.pending_request_id(&home.org, "grant_1"), None);
        attempt().unwrap();

        let ids: Vec<_> = server
            .finish()
            .iter()
            .map(|r| r.json()["request_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids.len(), 5);
        assert!(ids[..4].iter().all(|id| *id == pending));
        assert_ne!(ids[4], pending);
    }

    #[test]
    fn claude_rejects_malformed_grant_ids_without_http() {
        let server = MockServer::start(vec![]);
        let home = ClaudeHome::new();
        let client = home.client(&server);
        let long = "a".repeat(41);
        for id in ["", "UPPER", "has space", "../escape", long.as_str()] {
            assert!(error_text(client.consume("claude", id)).contains("malformed"));
        }
        assert!(server.finish().is_empty());
    }

    #[test]
    fn claude_maps_http_statuses_and_results() {
        let server = MockServer::start(vec![
            Reply::Json(401, json!({})),
            Reply::Json(403, json!({})),
            Reply::Json(429, json!({})),
            ok(json!({"result": "not_limited"})),
            ok(json!({"result": "already_used"})),
            ok(json!({"result": "ineligible"})),
            Reply::Json(401, json!({})),
            Reply::Json(429, json!({})),
        ]);
        let home = ClaudeHome::new();
        let client = home.client(&server);
        let consume = || client.consume("claude", "grant_1");
        for _ in 0..2 {
            let error = consume().unwrap_err();
            assert!(matches!(error, MehError::ProviderUnavailable { .. }));
            assert!(error.to_string().contains("signed out"));
            assert!(!error.to_string().contains("claude-secret"));
        }
        assert!(matches!(consume(), Err(MehError::RateLimited { .. })));
        assert!(error_text(consume()).contains("nothing to reset"));
        assert!(error_text(consume()).contains("already redeemed"));
        assert!(error_text(consume()).contains("no eligible"));
        assert!(error_text(client.fetch_usage("claude")).contains("signed out"));
        assert!(matches!(
            client.fetch_usage("claude"),
            Err(MehError::RateLimited { .. })
        ));
        assert_eq!(
            ResetCreditCoordinator::shared().pending_request_id(&home.org, "grant_1"),
            None
        );
        assert_eq!(server.finish().len(), 8);
    }

    #[test]
    fn claude_without_a_login_makes_no_request() {
        let server = MockServer::start(vec![]);
        let home = ClaudeHome::new();
        home.dir.write(
            ".claude.json",
            &json!({"oauthAccount": {"organizationUuid": "a/b"}}),
        );
        assert!(error_text(home.client(&server).consume("claude", "g")).contains("organization"));
        std::fs::remove_file(home.dir.0.join(".credentials.json")).unwrap();
        assert!(error_text(home.client(&server).fetch_usage("claude")).contains("sign-in"));
        assert!(server.finish().is_empty());
    }

    #[test]
    fn codex_fetch_parses_windows_and_sorts_credits() {
        let credit = |id: &str, expires: Value| json!({"id": id, "reset_type": "codex_rate_limits", "status": "available", "expires_at": expires});
        let server = MockServer::start(vec![
            ok(json!({"plan_type": "plus", "rate_limit": {
                "primary_window": {"used_percent": 12.0, "limit_window_seconds": 18000, "reset_at": 2_000},
                "secondary_window": {"used_percent": 34.0, "limit_window_seconds": 604800, "reset_after_seconds": 60},
            }})),
            ok(json!({"credits": [
                credit("never", Value::Null),
                credit("later", json!("2999-06-01T00:00:00Z")),
                credit("sooner", json!(FUTURE)),
                credit("expired", json!("1970-01-01T00:00:00Z")),
                with(credit("used", json!(FUTURE)), "status", json!("redeemed")),
                with(credit("other", json!(FUTURE)), "reset_type", json!("something_else")),
            ]})),
        ]);
        let usage = CodexUsageClient::new()
            .with_api_base(&server.base)
            .fetch_usage("codex", "codex-secret", Some("acct-1"), 1_000)
            .unwrap();
        let windows: Vec<_> = usage
            .windows
            .iter()
            .map(|w| (w.kind, w.used_percent, w.reset_at_unix, w.remaining_secs))
            .collect();
        assert_eq!(
            windows,
            vec![
                (QuotaWindowKind::Session5h, 12.0, Some(2_000), Some(1_000)),
                (QuotaWindowKind::Weekly1w, 34.0, Some(1_060), Some(60)),
            ]
        );
        let ids: Vec<_> = usage.reset_tickets.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["sooner", "later", "never"]);
        assert!(usage
            .reset_tickets
            .iter()
            .all(|t| t.remaining_count == Some(3) && t.label == "Codex Reset Credit"));
        assert_eq!(
            usage.reset_tickets[0].note.as_deref(),
            Some("Expires 2999-01-01T00:00:00Z")
        );

        let requests = server.finish();
        assert_eq!(requests[0].path, "/usage");
        assert_eq!(requests[1].path, "/rate-limit-reset-credits");
        for request in &requests {
            assert_eq!(request.method, "GET");
            assert_eq!(request.header("authorization"), Some("Bearer codex-secret"));
            assert_eq!(request.header("chatgpt-account-id"), Some("acct-1"));
            assert_eq!(request.header("openai-beta"), Some("codex-1"));
            assert_eq!(request.header("originator"), Some("Codex Desktop"));
        }
    }

    #[test]
    fn codex_monthly_plans_survive_missing_credits() {
        let usage = |plan: &str, seconds: u64| {
            ok(json!({"plan_type": plan, "rate_limit": {
                "primary_window": {"used_percent": 5.0, "limit_window_seconds": seconds},
            }}))
        };
        for (plan, seconds) in [("free", 18_000), ("go", 18_000), ("plus", 30 * 86_400)] {
            let server = MockServer::start(vec![usage(plan, seconds), Reply::Json(404, json!({}))]);
            let snapshot = CodexUsageClient::new()
                .with_api_base(&server.base)
                .fetch_usage("codex", "token", None, 0)
                .unwrap();
            assert_eq!(snapshot.windows.len(), 1);
            assert_eq!(snapshot.windows[0].kind, QuotaWindowKind::Monthly1m);
            assert!(snapshot.reset_tickets.is_empty());
            assert!(snapshot.source_note.is_some());
            let requests = server.finish();
            assert_eq!(requests[0].header("chatgpt-account-id"), None);
        }
    }

    #[test]
    fn codex_consume_uses_stable_ids_and_maps_codes() {
        let server = MockServer::start(vec![
            ok(json!({"code": "reset"})),
            ok(json!({"code": "already_redeemed"})),
            ok(json!({"code": "nothing_to_reset"})),
            ok(json!({"code": "no_credit"})),
            Reply::Drop,
            Reply::Json(401, json!({})),
            Reply::Json(429, json!({})),
        ]);
        // A fresh client each time, as after a restart.
        let consume = || {
            CodexUsageClient::new().with_api_base(&server.base).consume(
                "codex",
                "token",
                Some("acct-stable"),
                "credit-1",
            )
        };
        consume().unwrap();
        assert!(error_text(consume()).contains("already redeemed"));
        assert!(error_text(consume()).contains("nothing to reset"));
        assert!(error_text(consume()).contains("no eligible"));
        assert!(error_text(consume()).contains("request failed"));
        assert!(error_text(consume()).contains("signed out"));
        assert!(matches!(consume(), Err(MehError::RateLimited { .. })));

        let requests = server.finish();
        assert_eq!(requests.len(), 7);
        let expected = deterministic_request_id("acct-stable", "credit-1");
        for request in requests {
            assert_eq!(request.method, "POST");
            assert_eq!(request.path, "/rate-limit-reset-credits/consume");
            assert_eq!(request.header("chatgpt-account-id"), Some("acct-stable"));
            let body = request.json();
            assert_eq!(body["credit_id"], "credit-1");
            assert_eq!(body["redeem_request_id"], expected.as_str());
        }
    }

    #[test]
    fn account_key_survives_token_refresh() {
        let first = fake_jwt(json!({"sub": "user-1", "exp": 1}));
        let second = fake_jwt(json!({"sub": "user-1", "exp": 2}));
        assert_eq!(account_key(&first, None), "user-1");
        assert_eq!(account_key(&second, None), "user-1");
        assert_eq!(account_key(&first, Some("acct")), "acct");
        assert!(!account_key("opaque-token", None).contains("opaque-token"));
    }

    #[test]
    fn codex_adapter_tracks_usage_and_redeems_from_auth_json() {
        let credits = json!({"credits": [{"id": "c1", "reset_type": "codex_rate_limits", "status": "available", "expires_at": FUTURE}]});
        let usage =
            |used: f64| ok(json!({"rate_limit": {"primary_window": {"used_percent": used}}}));
        let server = MockServer::start(vec![
            usage(100.0),
            ok(credits),
            ok(json!({"code": "reset"})),
            usage(0.0),
            ok(json!({"credits": []})),
            // The re-probe after this confirmed reset fails.
            ok(json!({"code": "reset"})),
            Reply::Json(500, json!({})),
        ]);
        let home = TempDir::new();
        home.write(
            "auth.json",
            &json!({"tokens": {"access_token": "codex-secret", "account_id": "acct-2"}}),
        );
        let adapter = CodexCliAdapter::new(config("codex", meh_core::ProviderKind::CodexCli))
            .with_usage_client(CodexUsageClient::new().with_api_base(&server.base))
            .with_codex_home(&home.0);

        let before = adapter.fetch_usage().unwrap();
        assert_eq!(before.windows[0].used_percent, 100.0);
        assert_eq!(before.reset_tickets[0].id, "c1");
        let after = adapter.use_reset_ticket("c1").unwrap();
        assert_eq!(after.windows[0].used_percent, 0.0);
        assert!(after.reset_tickets.is_empty());
        let unrefreshed = adapter.use_reset_ticket("c2").unwrap();
        assert!(unrefreshed.windows.is_empty());
        assert!(unrefreshed.source_note.unwrap().contains("Reset succeeded"));

        let requests = server.finish();
        assert_eq!(requests.len(), 7);
        assert_eq!(
            requests[2].header("authorization"),
            Some("Bearer codex-secret")
        );
        assert_eq!(
            requests[2].json()["redeem_request_id"],
            deterministic_request_id("acct-2", "c1").as_str()
        );
    }

    #[test]
    fn chatgpt_adapter_uses_stored_login_and_account_claim() {
        use meh_config::credentials::{CredentialStore, InMemoryCredentialStore};
        let token =
            fake_jwt(json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acct-3"}}));
        let store = Arc::new(InMemoryCredentialStore::default());
        store
            .set_secret(
                "chatgpt",
                &json!({"issuer": "https://auth.openai.com", "client_id": "client", "subject": "subject", "saved_at_unix": 0,
                    "tokens": {"access_token": token, "refresh_token": "refresh", "id_token": "identity", "token_type": "Bearer",
                        "expires_in": u64::MAX, "scope": "chatgpt.tokens.use.direct"}})
                .to_string(),
            )
            .unwrap();
        let server = MockServer::start(vec![
            ok(json!({"code": "reset"})),
            ok(json!({"rate_limit": {}})),
            ok(json!({"credits": []})),
        ]);
        let dir = TempDir::new();
        let adapter = crate::chatgpt_oauth::ChatGptOAuthAdapter::new(
            config("chatgpt", meh_core::ProviderKind::ChatGptOAuth),
            store,
            dir.0.clone(),
        )
        .unwrap()
        .with_usage_client(CodexUsageClient::new().with_api_base(&server.base));
        adapter.use_reset_ticket("c1").unwrap();
        let requests = server.finish();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].header("chatgpt-account-id"), Some("acct-3"));
        assert_eq!(
            requests[0].header("authorization"),
            Some(format!("Bearer {token}").as_str())
        );
    }

    #[test]
    fn pending_keys_survive_uncertain_results_and_clear_when_settled() {
        let coordinator = ResetCreditCoordinator::new();
        let mut first = String::new();
        coordinator.redeem("a", "c", None, |id| {
            first = id.to_owned();
            ResetCreditOutcome::Unconfirmed
        });
        coordinator.redeem("a", "c", None, |id| {
            assert_eq!(id, first);
            ResetCreditOutcome::RateLimited
        });
        coordinator.redeem("a", "c", None, |id| {
            assert_ne!(id, first);
            ResetCreditOutcome::Reset
        });
    }

    #[test]
    fn request_id_is_stable_uuid() {
        let id = deterministic_request_id("account", "credit");
        assert_eq!(id, deterministic_request_id("account", "credit"));
        assert_ne!(id, deterministic_request_id("account", "other"));
        let parsed = Uuid::parse_str(&id).unwrap();
        assert_eq!(parsed.get_version_num(), 4);
        assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
    }

    #[test]
    fn same_account_is_serialized() {
        let coordinator = ResetCreditCoordinator::new();
        let active = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let coordinator = coordinator.clone();
                let active = active.clone();
                std::thread::spawn(move || {
                    coordinator.redeem("a", "c", None, |_| {
                        assert_eq!(active.fetch_add(1, Ordering::SeqCst), 0);
                        std::thread::sleep(Duration::from_millis(10));
                        active.fetch_sub(1, Ordering::SeqCst);
                        ResetCreditOutcome::Reset
                    })
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }
}
