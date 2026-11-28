//! Configuration loading, skill discovery, credential storage, and startup snapshot diffing.

pub mod credentials;
pub mod skills;
pub mod startup;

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
    pub theme: ThemeConfig,
    #[serde(default)]
    pub skills: SkillsConfig,
    #[serde(default)]
    pub sessions: SessionsConfig,
    #[serde(default)]
    pub orchestration: OrchestrationConfig,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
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
    #[serde(default = "default_true")]
    pub startup_usage_check: bool,
    #[serde(default = "default_poll_secs")]
    pub live_recovery_polling_secs: u64,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            default_provider: None,
            default_model: None,
            default_permission_mode: default_permission_mode(),
            startup_usage_check: true,
            live_recovery_polling_secs: default_poll_secs(),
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

fn default_true() -> bool {
    true
}
fn default_permission_mode() -> String {
    "ask".to_string()
}
fn default_poll_secs() -> u64 {
    30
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
            config.apply_file(&root.join(".meh/config.toml"))?;
        }
        Ok(config)
    }

    /// Apply only the keys present in an override table. Matching provider IDs
    /// replace their whole entries, and new providers are appended in file order.
    pub fn merge_from(&mut self, mut overrides: toml::Table) -> Result<()> {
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
}
