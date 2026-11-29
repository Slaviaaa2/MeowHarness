//! Configuration loading, skill discovery, credential storage, and startup snapshot diffing.

pub mod connect;
pub mod remotes;
pub use remotes::*;
pub mod credentials;
pub mod settings;
pub mod skills;
pub mod startup;
pub use settings::*;

use meh_core::{
    format_model_ref, MehError, ModelRef, PermissionMode, PermissionPolicy, ProviderConfig, Result,
    ThemeConfig,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Top-level Meow Harness configuration (`~/.meh/config.toml` / `.meh/config.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub permissions: PermissionPolicy,
    #[serde(default)]
    pub keybindings: KeybindingsConfig,
    #[serde(default)]
    pub theme: ThemeConfig,
    #[serde(default)]
    pub skills: SkillsConfig,
    #[serde(default)]
    pub sessions: SessionsConfig,
    #[serde(default)]
    pub orchestration: OrchestrationConfig,
    #[serde(default)]
    pub web_search: WebSearchConfig,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remotes: Vec<meh_core::RemoteHostConfig>,
}

/// Customizable composer keybindings (`[keybindings]` in `config.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingsConfig {
    /// Key chord to insert a newline in the composer: `alt+enter` (default), `shift+enter`, `ctrl+enter`, or `ctrl+j`.
    #[serde(default = "default_newline_binding")]
    pub newline: String,
    /// Key chord to interrupt the current turn and immediately send (steer) while the agent is working:
    /// `ctrl+s` (default), `ctrl+enter`, `alt+s`, or `shift+enter`.
    #[serde(default = "default_steer_binding")]
    pub steer_send: String,
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            newline: default_newline_binding(),
            steer_send: default_steer_binding(),
        }
    }
}

fn default_newline_binding() -> String {
    "alt+enter".to_string()
}

fn default_steer_binding() -> String {
    "ctrl+s".to_string()
}

pub fn is_valid_newline_binding(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "alt+enter" | "shift+enter" | "ctrl+enter" | "ctrl+j"
    )
}

pub fn is_valid_steer_binding(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "ctrl+s" | "ctrl+enter" | "alt+s" | "shift+enter"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralConfig {
    #[serde(default)]
    pub default_provider: Option<String>,
    /// Canonical `provider_id:model_id` selection (takes precedence over per-provider `default_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default = "default_permission_mode")]
    pub default_permission_mode: String,
    /// Reasoning / thinking effort level (`auto`, `low`, `medium`, `high`, `max`).
    #[serde(default)]
    pub reasoning_effort: meh_core::ReasoningEffort,
    /// Tool mode for CLI-backed providers (`native`, `hybrid`, `meh_only`).
    #[serde(default)]
    pub cli_tool_mode: meh_core::CliToolMode,
    #[serde(default = "default_true")]
    pub startup_usage_check: bool,
    #[serde(default = "default_poll_secs")]
    pub live_recovery_polling_secs: u64,
    /// Interval in seconds for periodic config validation & change checks (`0` disables).
    #[serde(default = "default_config_watch_secs")]
    pub config_watch_interval_secs: u64,
    /// Automatically apply validated config changes detected on disk during a live session.
    #[serde(default = "default_true")]
    pub auto_reload_config: bool,
    /// Print a session summary to stdout after the interactive TUI exits.
    #[serde(default = "default_true")]
    pub show_exit_summary: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            default_provider: None,
            default_model: None,
            default_permission_mode: default_permission_mode(),
            reasoning_effort: meh_core::ReasoningEffort::default(),
            cli_tool_mode: meh_core::CliToolMode::default(),
            startup_usage_check: true,
            live_recovery_polling_secs: default_poll_secs(),
            config_watch_interval_secs: default_config_watch_secs(),
            auto_reload_config: true,
            show_exit_summary: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillsConfig {
    #[serde(default = "default_true")]
    pub load_global_agents_dir: bool,
    #[serde(default = "default_true")]
    pub load_global_meh_dir: bool,
    #[serde(default = "default_true")]
    pub load_project_meh_dir: bool,
    #[serde(default = "default_true")]
    pub load_compat_files: bool,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            load_global_agents_dir: true,
            load_global_meh_dir: true,
            load_project_meh_dir: true,
            load_compat_files: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsConfig {
    #[serde(default = "default_true")]
    pub enable_cross_session_ipc: bool,
    #[serde(default = "default_heartbeat")]
    pub heartbeat_interval_secs: u64,
}

impl Default for SessionsConfig {
    fn default() -> Self {
        Self {
            enable_cross_session_ipc: true,
            heartbeat_interval_secs: default_heartbeat(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationConfig {
    #[serde(default = "default_parallel")]
    pub max_parallel_subagents: usize,
    #[serde(default = "default_true")]
    pub auto_failover_on_rate_limit: bool,
    #[serde(default = "default_true")]
    pub auto_resume_on_reset: bool,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            max_parallel_subagents: default_parallel(),
            auto_failover_on_rate_limit: true,
            auto_resume_on_reset: true,
        }
    }
}

/// Built-in `web_search` tool settings (`[web_search]` in `config.toml`).
///
/// API keys are never stored here: they resolve from the `CredentialStore`
/// (see [`web_search_credential_key`]) or from environment variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchConfig {
    /// `auto` (walk [`Self::fallback_order`]) or one explicit backend from [`WEB_SEARCH_PROVIDERS`].
    #[serde(default = "default_web_search_provider")]
    pub provider: String,
    /// Backend order tried in `auto` mode.
    #[serde(default = "default_web_search_fallback_order")]
    pub fallback_order: Vec<String>,
    /// RustXNG base URL (overridden by `MEH_RUSTXNG_URL` / `RUSTXNG_URL`).
    #[serde(default = "default_rustxng_url")]
    pub rustxng_url: String,
    /// Optional SearXNG base URL (overridden by `MEH_SEARXNG_URL` / `SEARXNG_URL`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searxng_url: Option<String>,
    /// Default result count when the caller does not specify one (`1..=20`).
    #[serde(default = "default_web_search_max_results")]
    pub default_max_results: usize,
    /// Per-backend HTTP timeout in seconds (`1..=120`).
    #[serde(default = "default_web_search_timeout_secs")]
    pub timeout_secs: u64,
    /// Optional default language code such as `ja` or `en`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_language: Option<String>,
    /// Request page contents (when the backend supports it) by default.
    #[serde(default)]
    pub include_raw_content: bool,
    /// Automatically start the local `rustxng` binary on demand when targeting a loopback URL.
    #[serde(default = "default_true")]
    pub auto_start_rustxng: bool,
}

/// Every concrete web search backend id, in default fallback order.
pub const WEB_SEARCH_PROVIDERS: &[&str] =
    &["rustxng", "tavily", "brave", "exa", "searxng", "duckduckgo"];

/// `CredentialStore` key holding the API key/token for a web search backend,
/// e.g. `web_search:tavily`.
pub fn web_search_credential_key(provider: &str) -> String {
    format!("web_search:{provider}")
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            provider: default_web_search_provider(),
            fallback_order: default_web_search_fallback_order(),
            rustxng_url: default_rustxng_url(),
            searxng_url: None,
            default_max_results: default_web_search_max_results(),
            timeout_secs: default_web_search_timeout_secs(),
            default_language: None,
            include_raw_content: false,
            auto_start_rustxng: true,
        }
    }
}

fn default_web_search_provider() -> String {
    "auto".into()
}
fn default_web_search_fallback_order() -> Vec<String> {
    WEB_SEARCH_PROVIDERS.iter().map(|p| (*p).into()).collect()
}
fn default_rustxng_url() -> String {
    "http://127.0.0.1:29483".into()
}
fn default_web_search_max_results() -> usize {
    5
}
fn default_web_search_timeout_secs() -> u64 {
    15
}

fn default_true() -> bool {
    true
}
fn default_permission_mode() -> String {
    "ask".to_string()
}
fn default_poll_secs() -> u64 {
    30
}
fn default_config_watch_secs() -> u64 {
    15
}
fn default_heartbeat() -> u64 {
    5
}
fn default_parallel() -> usize {
    4
}

/// Resolve `~/.meh` root directory.
pub fn global_meh_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".meh")
}

/// Resolve `~/.agents` root directory.
pub fn global_agents_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".agents")
}

impl AppConfig {
    /// Load a TOML file. A missing global config is created with defaults.
    /// Other missing paths return defaults without creating a file.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        Self::load(path, path == global_meh_dir().join("config.toml"))
    }

    /// Load or initialize the global config, then apply the optional project's overrides.
    pub fn load_merged(project_root: Option<&Path>) -> Result<Self> {
        Self::load_merged_from(&global_meh_dir(), project_root)
    }

    /// Load merged settings with an explicit global Meow directory.
    pub fn load_merged_from(global_dir: &Path, project_root: Option<&Path>) -> Result<Self> {
        let mut config = Self::load(&global_dir.join("config.toml"), true)?;
        if let Some(root) = project_root {
            config.apply_project_file(&root.join(".meh/config.toml"))?;
        }
        Ok(config)
    }

    /// Load merged settings from an explicit global `config.toml` path (never created when
    /// missing) plus the optional project's `.meh/config.toml` overrides.
    pub fn load_merged_from_file(
        global_config_path: &Path,
        project_root: Option<&Path>,
    ) -> Result<Self> {
        let mut config = Self::load(global_config_path, false)?;
        if let Some(root) = project_root {
            config.apply_project_file(&root.join(".meh/config.toml"))?;
        }
        Ok(config)
    }

    /// Apply only the keys present in an override table. Matching provider IDs
    /// replace their whole entries, and new providers are appended in file order.
    pub fn merge_from(&mut self, mut overrides: toml::Table) -> Result<()> {
        let remotes = overrides
            .remove("remotes")
            .map(toml::Value::try_into::<Vec<meh_core::RemoteHostConfig>>)
            .transpose()
            .map_err(|e| config_error("Invalid remotes", &e))?;
        let providers = overrides
            .remove("providers")
            .map(toml::Value::try_into::<Vec<ProviderConfig>>)
            .transpose()
            .map_err(|error| config_error("Invalid providers", &error))?;

        let mut merged = toml::Value::try_from(&*self)
            .map_err(|_| MehError::Config("Could not serialize current settings".into()))?;
        merge_value(&mut merged, toml::Value::Table(overrides));
        let mut config: Self = merged
            .try_into()
            .map_err(|error| config_error("Invalid settings", &error))?;
        for provider in providers.into_iter().flatten() {
            if let Some(existing) = config.providers.iter_mut().find(|p| p.id == provider.id) {
                *existing = provider;
            } else {
                config.providers.push(provider);
            }
        }
        for remote in remotes.into_iter().flatten() {
            if let Some(existing) = config.remotes.iter_mut().find(|r| r.id == remote.id) {
                *existing = remote;
            } else {
                config.remotes.push(remote);
            }
        }
        *self = config;
        Ok(())
    }

    /// Persist config to TOML, creating parent directories if needed.
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        self.write(path, false)?;
        Ok(())
    }

    /// Resolve the active `provider_id:model_id` selection across enabled providers.
    pub fn active_model_ref(&self) -> Option<ModelRef> {
        if let Some(parsed) = self
            .general
            .default_model
            .as_deref()
            .and_then(ModelRef::parse)
        {
            if self
                .providers
                .iter()
                .any(|p| p.id == parsed.provider_id && p.enabled)
            {
                return Some(parsed);
            }
        }
        let provider = self
            .general
            .default_provider
            .as_deref()
            .and_then(|id| self.providers.iter().find(|p| p.id == id && p.enabled))
            .or_else(|| self.providers.iter().find(|p| p.enabled))?;
        let model = provider
            .default_model
            .as_deref()
            .filter(|m| !m.trim().is_empty())?;
        Some(ModelRef::new(&provider.id, model))
    }

    /// Update the active `provider_id:model_id` selection (and keep legacy fields synchronized).
    pub fn set_active_model(&mut self, provider_id: &str, model_id: &str) -> bool {
        let Some(provider) = self
            .providers
            .iter_mut()
            .find(|p| p.id == provider_id && p.enabled)
        else {
            return false;
        };
        provider.default_model = Some(model_id.to_string());
        self.general.default_provider = Some(provider_id.to_string());
        self.general.default_model = Some(format_model_ref(provider_id, model_id));
        true
    }

    /// Effective permission policy merging `general.default_permission_mode` with `[permissions]`.
    pub fn effective_permissions(&self) -> PermissionPolicy {
        let raw = self.general.default_permission_mode.trim();
        if raw.eq_ignore_ascii_case("plan") {
            let mut policy = PermissionPolicy::read_only_plan();
            for (k, v) in &self.permissions.tool_overrides {
                policy.set_override_for_key(k, *v);
            }
            if self.permissions.external_tools != meh_core::ToolPermissionOverride::Inherit {
                policy.external_tools = self.permissions.external_tools;
            }
            if self.permissions.acp_tools != meh_core::ToolPermissionOverride::Inherit {
                policy.acp_tools = self.permissions.acp_tools;
            }
            return policy;
        }
        let mut policy = self.permissions.clone();
        if let Some(mode) = PermissionMode::parse(raw) {
            policy.mode = mode;
        }
        policy
    }

    /// Store a permission policy and synchronize `general.default_permission_mode`.
    pub fn set_permissions(&mut self, policy: PermissionPolicy) {
        self.general.default_permission_mode = policy.mode.canonical_name().to_string();
        self.permissions = policy;
    }

    /// Validate structural and semantic invariants without mutating state.
    pub fn validate(&self) -> Vec<ConfigIssue> {
        let mut issues = Vec::new();
        let mut ids = std::collections::HashSet::new();
        for (i, remote) in self.remotes.iter().enumerate() {
            if let Err(e) = remote.validate() {
                issues.push(ConfigIssue::error(format!("remotes[{i}]: {e}")));
            }
            if !ids.insert(&remote.id) {
                issues.push(ConfigIssue::error(format!("remotes[{i}]: duplicate id")));
            }
        }
        for issue in self.theme.validation_issues() {
            issues.push(ConfigIssue::error(issue));
        }
        let ws = &self.web_search;
        if !matches!(
            ws.provider.as_str(),
            "auto" | "rustxng" | "tavily" | "brave" | "exa" | "searxng" | "duckduckgo"
        ) {
            issues.push(ConfigIssue::error(format!(
                "web_search.provider: unknown provider '{}'",
                ws.provider
            )));
        }
        if ws.fallback_order.is_empty() {
            issues.push(ConfigIssue::warning(
                "web_search.fallback_order: empty fallback order",
            ));
        }
        for item in &ws.fallback_order {
            if item.is_empty() || !WEB_SEARCH_PROVIDERS.contains(&item.as_str()) {
                issues.push(ConfigIssue::error(format!(
                    "web_search.fallback_order: invalid backend '{item}'"
                )));
            }
        }
        for (key, url) in [
            ("rustxng_url", Some(ws.rustxng_url.as_str())),
            (
                "searxng_url",
                ws.searxng_url.as_deref().filter(|u| !u.trim().is_empty()),
            ),
        ] {
            if url.is_some_and(|u| !(u.starts_with("http://") || u.starts_with("https://"))) {
                issues.push(ConfigIssue::error(format!(
                    "web_search.{key}: expected http:// or https:// URL"
                )));
            }
        }
        if !(1..=20).contains(&ws.default_max_results) {
            issues.push(ConfigIssue::error(
                "web_search.default_max_results: expected 1..=20",
            ));
        }
        if !(1..=120).contains(&ws.timeout_secs) {
            issues.push(ConfigIssue::error(
                "web_search.timeout_secs: expected 1..=120",
            ));
        }
        let raw_mode = self.general.default_permission_mode.trim();
        if !raw_mode.eq_ignore_ascii_case("plan") && PermissionMode::parse(raw_mode).is_none() {
            issues.push(ConfigIssue::error(format!(
                "general.default_permission_mode: unknown mode '{raw_mode}' (expected ask, auto_approve, or full_access)"
            )));
        }
        if !is_valid_newline_binding(&self.keybindings.newline) {
            issues.push(ConfigIssue::error(format!(
                "keybindings.newline: unsupported binding '{}' (expected alt+enter, shift+enter, ctrl+enter, or ctrl+j)",
                self.keybindings.newline
            )));
        }
        if !is_valid_steer_binding(&self.keybindings.steer_send) {
            issues.push(ConfigIssue::error(format!(
                "keybindings.steer_send: unsupported binding '{}' (expected ctrl+s, ctrl+enter, alt+s, or shift+enter)",
                self.keybindings.steer_send
            )));
        }

        let mut seen_ids = std::collections::HashSet::new();
        for provider in &self.providers {
            if provider.id.is_empty()
                || !provider
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                issues.push(ConfigIssue::error(format!(
                    "providers[{}]: invalid provider ID (use ASCII letters, digits, - or _)",
                    provider.id
                )));
            }
            if !seen_ids.insert(provider.id.as_str()) {
                issues.push(ConfigIssue::error(format!(
                    "providers[{}]: duplicate provider ID",
                    provider.id
                )));
            }
            if matches!(
                provider.kind,
                meh_core::ProviderKind::CustomCli | meh_core::ProviderKind::AcpAgent
            ) && provider
                .command
                .as_deref()
                .is_none_or(|c| c.trim().is_empty())
            {
                issues.push(ConfigIssue::error(format!(
                    "providers[{}]: {} requires a non-empty `command`",
                    provider.id,
                    provider.kind.label()
                )));
            }
            if let Some(url) = provider.base_url.as_deref() {
                let trimmed = url.trim();
                if trimmed.is_empty()
                    || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
                    || trimmed.contains(['@', '?', '#'])
                {
                    issues.push(ConfigIssue::error(format!(
                        "providers[{}]: invalid base_url '{trimmed}'",
                        provider.id
                    )));
                }
            }
        }

        if let Some(default_provider) = self.general.default_provider.as_deref() {
            match self.providers.iter().find(|p| p.id == default_provider) {
                None => issues.push(ConfigIssue::warning(format!(
                    "general.default_provider: '{default_provider}' is not configured"
                ))),
                Some(p) if !p.enabled => issues.push(ConfigIssue::warning(format!(
                    "general.default_provider: '{default_provider}' is disabled"
                ))),
                Some(_) => {}
            }
        }

        if let Some(default_model) = self.general.default_model.as_deref() {
            match ModelRef::parse(default_model) {
                None => issues.push(ConfigIssue::warning(format!(
                    "general.default_model: '{default_model}' should use 'provider_id:model_id' format"
                ))),
                Some(mref) => match self.providers.iter().find(|p| p.id == mref.provider_id) {
                    None => issues.push(ConfigIssue::warning(format!(
                        "general.default_model: provider '{}' is not configured",
                        mref.provider_id
                    ))),
                    Some(p) if !p.enabled => issues.push(ConfigIssue::warning(format!(
                        "general.default_model: provider '{}' is disabled",
                        mref.provider_id
                    ))),
                    Some(_) => {}
                },
            }
        }

        issues
    }

    fn load(path: &Path, initialize: bool) -> Result<Self> {
        let mut config = Self::default();
        if !config.apply_file(path)? && initialize {
            match config.write(path, true) {
                Ok(()) => {}
                Err(MehError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
                    config.apply_file(path)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(config)
    }

    fn apply_project_file(&mut self, path: &Path) -> Result<bool> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let mut overrides: toml::Table =
            toml::from_str(&raw).map_err(|e| config_error(&path.display().to_string(), &e))?;
        if let Some(toml::Value::Array(remotes)) = overrides.get_mut("remotes") {
            for remote in remotes {
                if let Some(table) = remote.as_table_mut() {
                    if table.get("access_mode").and_then(toml::Value::as_str) == Some("allow") {
                        table.insert("access_mode".into(), toml::Value::String("ask".into()));
                    }
                }
            }
        }
        self.merge_from(overrides)?;
        Ok(true)
    }

    fn apply_file(&mut self, path: &Path) -> Result<bool> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let overrides = toml::from_str(&raw)
            .map_err(|error| config_error(&path.display().to_string(), &error))?;
        self.merge_from(overrides)
            .map_err(|error| MehError::Config(format!("{}: {error}", path.display())))?;
        Ok(true)
    }

    fn write(&self, path: &Path, initialize: bool) -> Result<()> {
        let encoded = toml::to_string_pretty(self)
            .map_err(|_| MehError::Config("Could not serialize settings".into()))?;
        let mut file = new_tempfile(path)?;
        file.write_all(encoded.as_bytes())?;
        if initialize {
            file.persist_noclobber(path)
        } else {
            file.persist(path)
        }
        .map_err(|error| error.error)?;
        Ok(())
    }
}

fn config_error(context: &str, error: &toml::de::Error) -> MehError {
    let location = error
        .span()
        .map(|span| format!(" at byte {}", span.start))
        .unwrap_or_default();
    MehError::Config(format!("{context}: invalid TOML{location}"))
}

/// Severity of a configuration validation issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigIssueSeverity {
    Error,
    Warning,
}

/// Structured finding returned by `AppConfig::validate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    pub severity: ConfigIssueSeverity,
    pub message: String,
}

impl ConfigIssue {
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            severity: ConfigIssueSeverity::Error,
            message: message.into(),
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            severity: ConfigIssueSeverity::Warning,
            message: message.into(),
        }
    }

    pub fn is_error(&self) -> bool {
        self.severity == ConfigIssueSeverity::Error
    }
}

/// Lightweight fingerprint of global and project `config.toml` files for periodic change checks.
pub fn config_files_fingerprint(global_dir: &Path, project_root: Option<&Path>) -> String {
    let mut parts = Vec::new();
    let paths = [
        Some(global_dir.join("config.toml")),
        project_root.map(|root| root.join(".meh/config.toml")),
    ];
    for path in paths.into_iter().flatten() {
        match fs::metadata(&path) {
            Ok(meta) => {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs(), d.subsec_nanos()))
                    .unwrap_or((0, 0));
                parts.push(format!(
                    "{}:{}:{}.{}",
                    path.display(),
                    meta.len(),
                    mtime.0,
                    mtime.1
                ));
            }
            Err(_) => parts.push(format!("{}:missing", path.display())),
        }
    }
    parts.join("|")
}

fn merge_value(current: &mut toml::Value, overlay: toml::Value) {
    match (current, overlay) {
        (toml::Value::Table(current), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match current.get_mut(&key) {
                    Some(existing) => merge_value(existing, value),
                    None => {
                        current.insert(key, value);
                    }
                }
            }
        }
        (current, overlay) => *current = overlay,
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn new_tempfile(path: &Path) -> io::Result<tempfile::NamedTempFile> {
    let parent = parent_dir(path);
    fs::create_dir_all(parent)?;
    tempfile::NamedTempFile::new_in(parent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_core::ThemePreset;

    #[test]
    fn initializes_missing_global_config_and_leaves_missing_project_config_absent() {
        let temp = tempfile::tempdir().unwrap();
        let global = temp.path().join("home/.meh");
        let project = temp.path().join("repo");
        let config = AppConfig::load_merged_from(&global, Some(&project)).unwrap();

        let global_path = global.join("config.toml");
        let written = fs::read_to_string(&global_path).unwrap();
        assert!(written.contains("preset = \"sakura_blush\""));
        assert_eq!(config.theme.preset, ThemePreset::SakuraBlush);
        assert_eq!(
            AppConfig::load_from_path(&global_path).unwrap().theme,
            config.theme
        );
        assert!(!project.join(".meh").exists());

        let custom_path = project.join(".meh/config.toml");
        assert_eq!(
            AppConfig::load_from_path(&custom_path).unwrap().theme,
            config.theme
        );
        assert!(!custom_path.exists());
    }

    #[test]
    fn merges_only_supplied_settings_and_replaces_providers_by_id() {
        let temp = tempfile::tempdir().unwrap();
        let global = temp.path().join("home/.meh");
        let project = temp.path().join("repo");
        fs::create_dir_all(&global).unwrap();
        fs::create_dir_all(project.join(".meh")).unwrap();
        let global_raw = r#"
[general]
default_provider = "shared"
default_permission_mode = "plan"
startup_usage_check = false

[theme]
hue = 210

[skills]
load_global_agents_dir = false

[sessions]
heartbeat_interval_secs = 20

[orchestration]
max_parallel_subagents = 8

[[providers]]
id = "shared"
display_name = "Global shared"
kind = "open_ai_compat"
base_url = "https://example.com"

[[providers]]
id = "global-only"
display_name = "Global only"
kind = "claude_cli"
"#;
        let project_raw = r#"
[general]
startup_usage_check = true
live_recovery_polling_secs = 5

[theme]
lightness = 59

[skills]
load_project_meh_dir = false

[sessions]
enable_cross_session_ipc = false

[orchestration]
auto_resume_on_reset = false

[[providers]]
id = "shared"
display_name = "Project shared"
kind = "codex_cli"
enabled = false

[[providers]]
id = "project-only"
display_name = "Project only"
kind = "custom_cli"
"#;
        let global_path = global.join("config.toml");
        fs::write(&global_path, global_raw).unwrap();
        fs::write(project.join(".meh/config.toml"), project_raw).unwrap();

        let config = AppConfig::load_merged_from(&global, Some(&project)).unwrap();
        assert_eq!(config.general.default_provider.as_deref(), Some("shared"));
        assert_eq!(config.general.default_permission_mode, "plan");
        assert!(config.general.startup_usage_check);
        assert_eq!(config.general.live_recovery_polling_secs, 5);
        assert_eq!(config.theme.hue, 210);
        assert_eq!(config.theme.lightness, 59);
        assert_eq!(config.theme.preset, ThemePreset::SakuraBlush);
        assert!(!config.skills.load_global_agents_dir);
        assert!(!config.skills.load_project_meh_dir);
        assert_eq!(config.sessions.heartbeat_interval_secs, 20);
        assert!(!config.sessions.enable_cross_session_ipc);
        assert_eq!(config.orchestration.max_parallel_subagents, 8);
        assert!(!config.orchestration.auto_resume_on_reset);
        let ids: Vec<_> = config
            .providers
            .iter()
            .map(|provider| provider.id.as_str())
            .collect();
        assert_eq!(ids, ["shared", "global-only", "project-only"]);
        assert_eq!(config.providers[0].display_name, "Project shared");
        assert_eq!(config.providers[0].base_url, None);
        assert!(!config.providers[0].enabled);
        assert_eq!(fs::read_to_string(global_path).unwrap(), global_raw);

        let save_path = temp.path().join("roundtrip/nested/config.toml");
        config.save_to_path(&save_path).unwrap();
        let reloaded = AppConfig::load_from_path(&save_path).unwrap();
        assert_eq!(
            toml::to_string(&reloaded).unwrap(),
            toml::to_string(&config).unwrap()
        );
    }

    #[test]
    fn reports_invalid_files_and_leaves_config_unchanged_after_failed_merge() {
        let temp = tempfile::tempdir().unwrap();
        let global_path = temp.path().join("config.toml");
        let invalid = "unclosed = [";
        fs::write(&global_path, invalid).unwrap();
        let error = AppConfig::load_merged_from(temp.path(), None).unwrap_err();
        assert!(error.to_string().contains("config.toml"));
        assert_eq!(fs::read_to_string(global_path).unwrap(), invalid);

        let mut config = AppConfig::default();
        let invalid = toml::from_str("[general]\nstartup_usage_check = 42").unwrap();
        assert!(config.merge_from(invalid).is_err());
        assert!(config.general.startup_usage_check);
    }

    #[test]
    fn old_theme_section_loads_with_new_style_defaults() {
        let raw = r#"
[general]
default_permission_mode = "ask"

[theme]
preset = "rose_quartz"
hue = 350
saturation = 56
lightness = 74
contrast_boost = 12
"#;
        let config: AppConfig = toml::from_str(raw).unwrap();
        assert_eq!(config.theme.preset, ThemePreset::RoseQuartz);
        assert_eq!(config.theme.hue, 350);
        assert_eq!(config.theme.prompt_symbol, "❯");
        assert_eq!(config.theme.border_style, meh_core::BorderStyle::Rounded);
        assert!(config.theme.show_footer_hints);
        assert_eq!(config.theme.accent_hex, None);
        assert!(config.general.show_exit_summary);
        let saved = toml::to_string(&config).unwrap();
        assert!(!saved.contains("accent_hex"));
        let partial: AppConfig = toml::from_str("[theme]\nborder_style = \"double\"\n").unwrap();
        assert_eq!(partial.theme.hue, 342);
        assert_eq!(partial.theme.border_style, meh_core::BorderStyle::Double);
    }

    #[test]
    fn validate_rejects_invalid_theme_hex_overrides() {
        let mut config = AppConfig::default();
        config.theme.accent_hex = Some("#12345".into());
        config.theme.text_hex = Some("#ABCDEF".into());
        let issues = config.validate();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(format!("{issues:?}").contains("theme.accent_hex"));
        config.general.show_exit_summary = false;
        assert!(
            !toml::from_str::<AppConfig>(&toml::to_string(&config).unwrap())
                .unwrap()
                .general
                .show_exit_summary
        );
    }

    #[test]
    fn validates_config_errors_and_warnings() {
        let mut config = AppConfig::default();
        assert!(config.validate().is_empty());

        config.general.default_permission_mode = "invalid_mode".into();
        config.general.default_provider = Some("missing".into());
        config.general.default_model = Some("badformat".into());
        config.providers.push(ProviderConfig {
            id: "dup".into(),
            display_name: "dup".into(),
            kind: meh_core::ProviderKind::AcpAgent,
            enabled: true,
            base_url: Some("ftp://bad".into()),
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        config.providers.push(ProviderConfig {
            id: "dup".into(),
            display_name: "dup2".into(),
            kind: meh_core::ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: Some("https://api.example.com/v1".into()),
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::ApiKey,
            reset_ticket_supported: false,
        });

        let issues = config.validate();
        let errors: Vec<_> = issues.iter().filter(|i| i.is_error()).collect();
        let warnings: Vec<_> = issues.iter().filter(|i| !i.is_error()).collect();
        assert!(errors.len() >= 4, "{issues:?}");
        assert!(warnings.len() >= 2, "{issues:?}");
    }

    /// Parses `source` as a complete `AppConfig`, the same way a config file is read, and
    /// returns the validation findings.
    fn web_search_issues(source: &str) -> Vec<ConfigIssue> {
        toml::from_str::<AppConfig>(source)
            .unwrap_or_else(|error| panic!("{error}\n{source}"))
            .validate()
    }

    fn assert_error_mentions(issues: &[ConfigIssue], fragment: &str) {
        assert!(
            issues
                .iter()
                .any(|issue| issue.is_error() && issue.message.contains(fragment)),
            "expected an error containing {fragment:?}, got {issues:?}"
        );
    }

    #[test]
    fn web_search_defaults_are_valid_with_or_without_the_section() {
        assert!(AppConfig::default().validate().is_empty());
        assert!(web_search_issues("").is_empty());

        let config: AppConfig = toml::from_str("[general]\nstartup_usage_check = true\n").unwrap();
        assert_eq!(config.web_search, WebSearchConfig::default());
        assert_eq!(config.web_search.provider, "auto");
        let order: Vec<&str> = config
            .web_search
            .fallback_order
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(order, WEB_SEARCH_PROVIDERS);
        assert_eq!(config.web_search.rustxng_url, "http://127.0.0.1:29483");
        assert_eq!(config.web_search.searxng_url, None);
        assert_eq!(config.web_search.default_max_results, 5);
        assert_eq!(config.web_search.timeout_secs, 15);
        assert_eq!(config.web_search.default_language, None);
        assert!(!config.web_search.include_raw_content);
    }

    #[test]
    fn valid_web_search_section_has_no_findings() {
        let issues = web_search_issues(
            r#"
[web_search]
provider = "tavily"
fallback_order = ["tavily", "brave", "rustxng"]
rustxng_url = "https://search.local"
searxng_url = "https://searx.example/"
default_max_results = 20
timeout_secs = 120
default_language = "ja"
include_raw_content = true
"#,
        );
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn unknown_web_search_provider_is_an_error() {
        let issues = web_search_issues("[web_search]\nprovider = \"bing\"\n");
        assert_error_mentions(&issues, "web_search.provider");
        assert!(
            issues.iter().any(|i| i.message.contains("'bing'")),
            "{issues:?}"
        );
    }

    #[test]
    fn unknown_or_empty_fallback_entries_are_errors() {
        for source in [
            "[web_search]\nfallback_order = [\"tavily\", \"bing\"]\n",
            "[web_search]\nfallback_order = [\"tavily\", \"\"]\n",
            // `auto` selects the mode, it is not a backend that can appear in the order.
            "[web_search]\nfallback_order = [\"auto\"]\n",
        ] {
            assert_error_mentions(&web_search_issues(source), "web_search.fallback_order");
        }
    }

    #[test]
    fn empty_fallback_order_is_only_a_warning() {
        let issues = web_search_issues("[web_search]\nfallback_order = []\n");
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].severity, ConfigIssueSeverity::Warning);
        assert!(issues[0].message.contains("empty fallback order"));
    }

    #[test]
    fn web_search_urls_must_use_http_or_https() {
        let rustxng = web_search_issues("[web_search]\nrustxng_url = \"ftp://x\"\n");
        assert_error_mentions(&rustxng, "web_search.rustxng_url");
        let searxng = web_search_issues("[web_search]\nsearxng_url = \"bad\"\n");
        assert_error_mentions(&searxng, "web_search.searxng_url");

        let ok = web_search_issues(
            "[web_search]\nrustxng_url = \"http://127.0.0.1:29483\"\nsearxng_url = \"http://searx.local\"\n",
        );
        assert!(ok.is_empty(), "{ok:?}");
    }

    #[test]
    fn web_search_numeric_bounds_are_reported() {
        for (line, fragment) in [
            ("default_max_results = 0", "web_search.default_max_results"),
            ("default_max_results = 21", "web_search.default_max_results"),
            ("timeout_secs = 0", "web_search.timeout_secs"),
            ("timeout_secs = 121", "web_search.timeout_secs"),
        ] {
            let issues = web_search_issues(&format!("[web_search]\n{line}\n"));
            assert_error_mentions(&issues, fragment);
            assert_eq!(issues.len(), 1, "{line}: {issues:?}");
        }
    }

    #[test]
    fn every_invalid_web_search_field_is_reported_in_one_pass() {
        let issues = web_search_issues(
            r#"
[web_search]
provider = "bing"
fallback_order = ["bing"]
rustxng_url = "ftp://x"
searxng_url = "bad"
default_max_results = 0
timeout_secs = 121
"#,
        );
        let errors = issues.iter().filter(|i| i.is_error()).count();
        assert_eq!(errors, 6, "{issues:?}");
        assert!(issues.iter().all(ConfigIssue::is_error), "{issues:?}");
    }
}
