//! Typed registry of user-editable settings and the helpers that persist them.
//!
//! Every setting is described by a [`SettingSpec`] (dotted key, category, value kind and
//! label). [`AppConfig`] reads and writes values through their string form, validating them
//! against the spec, while the `*_in_scope` functions persist sparse overrides into either the
//! global `config.toml` or the project's `.meh/config.toml`.

use super::*;

/// Where a setting or provider change is persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigScope {
    /// The user-wide `config.toml` (normally `~/.meh/config.toml`).
    #[default]
    Global,
    /// The current project's `.meh/config.toml`.
    Project,
}

impl ConfigScope {
    /// Lowercase name shown in the UI: `"global"` or `"project"`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }

    /// Returns the other scope (global ↔ project).
    pub fn toggle(self) -> Self {
        match self {
            Self::Global => Self::Project,
            Self::Project => Self::Global,
        }
    }
}

/// Groups related settings. Each category maps to exactly one TOML section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingCategory {
    /// The `[general]` section: default provider/model, permission mode, polling and reload.
    General,
    /// The `[keybindings]` section: composer newline and steer chords.
    Keybindings,
    /// The `[skills]` section: which instruction and skill directories are loaded.
    Skills,
    /// The `[sessions]` section: cross-session IPC and heartbeat.
    Sessions,
    /// The `[orchestration]` section: subagent concurrency and rate-limit handling.
    Orchestration,
    WebSearch,
}

impl SettingCategory {
    /// Every category, in display order.
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Keybindings,
        Self::Skills,
        Self::Sessions,
        Self::Orchestration,
        Self::WebSearch,
    ];

    /// Human-readable heading for the category.
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Keybindings => "Keybindings",
            Self::Skills => "Skills",
            Self::Sessions => "Sessions",
            Self::Orchestration => "Orchestration",
            Self::WebSearch => "Web Search",
        }
    }

    /// TOML table name that holds this category's keys.
    pub fn section(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Keybindings => "keybindings",
            Self::Skills => "skills",
            Self::Sessions => "sessions",
            Self::Orchestration => "orchestration",
            Self::WebSearch => "web_search",
        }
    }
}

/// Value domain of a setting. It decides how input is validated and how the value is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    /// `true` or `false`. Input also accepts `on`/`off`, `yes`/`no` and `1`/`0`, case-insensitively.
    Bool,
    /// One of a fixed set of lowercase choices. Input is lowercased before the check.
    Enum(&'static [&'static str]),
    /// Unsigned integer within the inclusive range `min..=max`.
    Integer {
        /// Smallest accepted value.
        min: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// Free-form text that may be unset. Empty input, `none` or `unset` clears it.
    OptionalString,
    /// Required non-empty free-form text.
    Text,
    /// Comma-separated list of strings.
    StringList,
}

impl SettingKind {
    /// Human-readable value domain, e.g. `bool`, `enum: a|b`, `integer 1..=3600`, `string?`.
    pub fn describe(self) -> String {
        match self {
            Self::Bool => "bool".into(),
            Self::Enum(choices) => format!("enum: {}", choices.join("|")),
            Self::Integer { min, max } => format!("integer {min}..={max}"),
            Self::OptionalString => "string?".into(),
            Self::Text => "string".into(),
            Self::StringList => "list".into(),
        }
    }
}

/// Metadata describing one user-editable setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingSpec {
    /// Dotted identifier such as `general.default_model`.
    pub key: &'static str,
    /// Category, which also determines the TOML section.
    pub category: SettingCategory,
    /// Value domain used for validation and storage.
    pub kind: SettingKind,
    /// Short label shown in settings UIs.
    pub description: &'static str,
}

impl SettingSpec {
    /// Field name within the section: the part of [`Self::key`] after the dot.
    pub fn field(&self) -> &'static str {
        self.key.split_once('.').unwrap().1
    }

    /// String form of the built-in default, as returned by [`AppConfig::get_setting`].
    /// An empty string means the value is unset.
    pub fn default_value(&self) -> String {
        AppConfig::default()
            .get_setting(self.key)
            .unwrap_or_default()
    }

    /// Allowed values for `Bool` (`true`/`false`) and `Enum` settings. Empty for other kinds.
    pub fn choices(&self) -> Vec<&'static str> {
        match self.kind {
            SettingKind::Bool => vec!["true", "false"],
            SettingKind::Enum(v) => v.to_vec(),
            _ => vec![],
        }
    }
}

use SettingCategory::*;
use SettingKind::*;

macro_rules! spec {
    ($key:literal, $cat:ident, $kind:expr, $desc:literal) => {
        SettingSpec {
            key: $key,
            category: $cat,
            kind: $kind,
            description: $desc,
        }
    };
}

static SPECS: &[SettingSpec] = &[
    spec!(
        "general.default_provider",
        General,
        OptionalString,
        "Default provider"
    ),
    spec!(
        "general.default_model",
        General,
        OptionalString,
        "Default model"
    ),
    spec!(
        "general.default_permission_mode",
        General,
        Enum(&["ask", "auto_approve", "full_access", "plan"]),
        "Default permission mode"
    ),
    spec!(
        "general.reasoning_effort",
        General,
        Enum(&["auto", "low", "medium", "high", "max"]),
        "Reasoning / thinking effort level"
    ),
    spec!(
        "general.cli_tool_mode",
        General,
        Enum(&["native", "hybrid", "meh_only"]),
        "Tool mode for CLI providers (native | hybrid | meh_only)"
    ),
    spec!(
        "general.startup_usage_check",
        General,
        Bool,
        "Check usage at startup"
    ),
    spec!(
        "general.live_recovery_polling_secs",
        General,
        Integer { min: 1, max: 3600 },
        "Recovery polling interval"
    ),
    spec!(
        "general.config_watch_interval_secs",
        General,
        Integer { min: 0, max: 3600 },
        "Config watch interval"
    ),
    spec!(
        "general.auto_reload_config",
        General,
        Bool,
        "Reload configuration automatically"
    ),
    spec!(
        "general.show_exit_summary",
        General,
        Bool,
        "Print a session summary after quitting the TUI"
    ),
    spec!(
        "keybindings.newline",
        Keybindings,
        Enum(&["alt+enter", "shift+enter", "ctrl+enter", "ctrl+j"]),
        "Newline binding"
    ),
    spec!(
        "keybindings.steer_send",
        Keybindings,
        Enum(&["ctrl+s", "ctrl+enter", "alt+s", "shift+enter"]),
        "Steer binding"
    ),
    spec!(
        "skills.load_global_agents_dir",
        Skills,
        Bool,
        "Load global agents"
    ),
    spec!(
        "skills.load_global_meh_dir",
        Skills,
        Bool,
        "Load global skills"
    ),
    spec!(
        "skills.load_project_meh_dir",
        Skills,
        Bool,
        "Load project skills"
    ),
    spec!(
        "skills.load_compat_files",
        Skills,
        Bool,
        "Load compatibility files"
    ),
    spec!(
        "sessions.enable_cross_session_ipc",
        Sessions,
        Bool,
        "Enable cross-session IPC"
    ),
    spec!(
        "sessions.heartbeat_interval_secs",
        Sessions,
        Integer { min: 1, max: 300 },
        "Heartbeat interval"
    ),
    spec!(
        "orchestration.max_parallel_subagents",
        Orchestration,
        Integer { min: 1, max: 64 },
        "Maximum parallel subagents"
    ),
    spec!(
        "orchestration.auto_failover_on_rate_limit",
        Orchestration,
        Bool,
        "Fail over on rate limit"
    ),
    spec!(
        "orchestration.auto_resume_on_reset",
        Orchestration,
        Bool,
        "Resume on reset"
    ),
    spec!(
        "web_search.provider",
        WebSearch,
        Enum(&[
            "auto",
            "rustxng",
            "tavily",
            "brave",
            "exa",
            "searxng",
            "duckduckgo"
        ]),
        "Search provider"
    ),
    spec!(
        "web_search.fallback_order",
        WebSearch,
        StringList,
        "Search fallback order"
    ),
    spec!("web_search.rustxng_url", WebSearch, Text, "RustXNG URL"),
    spec!(
        "web_search.searxng_url",
        WebSearch,
        OptionalString,
        "SearXNG URL"
    ),
    spec!(
        "web_search.default_max_results",
        WebSearch,
        Integer { min: 1, max: 20 },
        "Default maximum results"
    ),
    spec!(
        "web_search.timeout_secs",
        WebSearch,
        Integer { min: 1, max: 120 },
        "Search timeout"
    ),
    spec!(
        "web_search.default_language",
        WebSearch,
        OptionalString,
        "Default language"
    ),
    spec!(
        "web_search.include_raw_content",
        WebSearch,
        Bool,
        "Include raw content"
    ),
    spec!(
        "web_search.auto_start_rustxng",
        WebSearch,
        Bool,
        "Auto-start local RustXNG"
    ),
];

/// Returns the full registry of user-editable settings, in category order.
pub fn setting_specs() -> &'static [SettingSpec] {
    SPECS
}

/// Looks up a setting by its full dotted key or bare field name (`newline` for
/// `keybindings.newline`), ignoring ASCII case and surrounding whitespace.
/// Returns `None` when the name is unknown or matches more than one setting.
pub fn find_setting(key: &str) -> Option<&'static SettingSpec> {
    let key = key.trim();
    let mut found = SPECS
        .iter()
        .filter(|s| s.key.eq_ignore_ascii_case(key) || s.field().eq_ignore_ascii_case(key));
    let first = found.next()?;
    if found.next().is_some() {
        None
    } else {
        Some(first)
    }
}

fn spec(key: &str) -> Result<&'static SettingSpec> {
    find_setting(key).ok_or_else(|| MehError::Config(format!("Unknown setting: {key}")))
}

impl AppConfig {
    /// Convenience wrapper around [`setting_specs`].
    pub fn setting_specs() -> &'static [SettingSpec] {
        setting_specs()
    }

    /// Returns the current value of `key` in its string form. Unset optional values yield an
    /// empty string. Errors when the key is not registered.
    pub fn get_setting(&self, key: &str) -> Result<String> {
        let s = spec(key)?;
        let value = toml::Value::try_from(self).map_err(|e| MehError::Config(format!("{e}")))?;
        Ok(value
            .get(s.category.section())
            .and_then(|v| v.get(s.field()))
            .map(|v| match v {
                toml::Value::String(x) => x.clone(),
                toml::Value::Array(xs) => xs
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>()
                    .join(","),
                _ => v.to_string(),
            })
            .unwrap_or_default())
    }

    /// Validates `raw` against the setting's kind and stores it in memory only (nothing is
    /// written to disk). Returns the canonical string that was stored, or an empty string when
    /// an optional value was cleared. Errors on unknown keys and invalid values, leaving the
    /// config unchanged.
    pub fn set_setting(&mut self, key: &str, raw: &str) -> Result<String> {
        let s = spec(key)?;
        let input = raw.trim();
        let lower = input.to_ascii_lowercase();
        let value = match s.kind {
            Bool => toml::Value::Boolean(match lower.as_str() {
                "true" | "on" | "yes" | "1" => true,
                "false" | "off" | "no" | "0" => false,
                _ => {
                    return Err(MehError::Config(format!(
                        "{}: expected true or false",
                        s.key
                    )))
                }
            }),
            Integer { min, max } => {
                let n = input
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| {
                        MehError::Config(format!("{}: expected integer {min}..={max}", s.key))
                    })?;
                toml::Value::Integer(n as i64)
            }
            Enum(choices) => {
                let canonical = if s.key == "general.default_permission_mode" && lower != "plan" {
                    PermissionMode::parse(&lower)
                        .map(|m| m.canonical_name().to_string())
                        .unwrap_or(lower)
                } else if s.key == "general.reasoning_effort" {
                    meh_core::ReasoningEffort::parse(&lower)
                        .map(|e| e.canonical_name().to_string())
                        .unwrap_or(lower)
                } else if s.key == "general.cli_tool_mode" {
                    meh_core::CliToolMode::parse(&lower)
                        .map(|m| m.canonical_name().to_string())
                        .unwrap_or(lower)
                } else {
                    lower
                };
                if !choices.contains(&canonical.as_str()) {
                    return Err(MehError::Config(format!(
                        "{}: expected {}",
                        s.key,
                        choices.join(", ")
                    )));
                }
                toml::Value::String(canonical)
            }
            OptionalString => {
                if input.is_empty() || matches!(lower.as_str(), "none" | "unset") {
                    return self.clear_optional(s);
                }
                if s.key.ends_with("_url")
                    && !(input.starts_with("http://") || input.starts_with("https://"))
                {
                    return Err(MehError::Config(format!(
                        "{}: expected http:// or https:// URL",
                        s.key
                    )));
                }
                if s.key == "general.default_provider"
                    && !self.providers.iter().any(|p| p.id == input)
                {
                    return Err(MehError::Config(format!("Unknown provider: {input}")));
                }
                if s.key == "general.default_model" {
                    let m = ModelRef::parse(input)
                        .ok_or_else(|| MehError::Config("Expected provider_id:model_id".into()))?;
                    if !self.providers.iter().any(|p| p.id == m.provider_id) {
                        return Err(MehError::Config(format!(
                            "Unknown provider: {}",
                            m.provider_id
                        )));
                    }
                    toml::Value::String(format_model_ref(&m.provider_id, &m.model_id))
                } else {
                    toml::Value::String(input.into())
                }
            }
            Text => {
                if input.is_empty() {
                    return Err(MehError::Config(format!("{}: must not be empty", s.key)));
                }
                if s.key == "web_search.rustxng_url"
                    && !(input.starts_with("http://") || input.starts_with("https://"))
                {
                    return Err(MehError::Config(format!(
                        "{}: expected http:// or https:// URL",
                        s.key
                    )));
                }
                toml::Value::String(input.into())
            }
            StringList => {
                if input.is_empty() {
                    return Err(MehError::Config(format!(
                        "{}: list must not be empty",
                        s.key
                    )));
                }
                let mut values = Vec::new();
                for item in input.split(',').map(str::trim) {
                    let item = item.to_ascii_lowercase();
                    if item.is_empty() || !super::WEB_SEARCH_PROVIDERS.contains(&item.as_str()) {
                        return Err(MehError::Config(format!(
                            "{}: unknown or empty backend '{item}'",
                            s.key
                        )));
                    }
                    if !values.contains(&item) {
                        values.push(item);
                    }
                }
                toml::Value::Array(values.into_iter().map(toml::Value::String).collect())
            }
        };
        let canonical = match &value {
            toml::Value::String(v) => v.clone(),
            toml::Value::Array(xs) => xs
                .iter()
                .filter_map(toml::Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            _ => value.to_string(),
        };
        let mut section = toml::Table::new();
        section.insert(s.field().into(), value);
        let mut table = toml::Table::new();
        table.insert(s.category.section().into(), toml::Value::Table(section));
        self.merge_from(table)?;
        if s.key == "general.default_permission_mode" {
            if let Some(mode) = PermissionMode::parse(&canonical) {
                self.permissions.mode = mode;
            }
        }
        Ok(canonical)
    }

    fn clear_optional(&mut self, s: &SettingSpec) -> Result<String> {
        match s.key {
            "general.default_provider" => self.general.default_provider = None,
            "general.default_model" => self.general.default_model = None,
            "web_search.searxng_url" => self.web_search.searxng_url = None,
            "web_search.default_language" => self.web_search.default_language = None,
            _ => return Err(MehError::Config("Not optional".into())),
        };
        Ok(String::new())
    }

    /// Restores `key` to its built-in default in memory. Errors on unknown keys.
    pub fn reset_setting(&mut self, key: &str) -> Result<()> {
        let s = spec(key)?;
        let default = s.default_value();
        self.set_setting(s.key, &default)?;
        Ok(())
    }

    /// Enables or disables the in-memory provider with the given id. Errors when the id is unknown.
    pub fn set_provider_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| MehError::Config(format!("Unknown provider: {id}")))?
            .enabled = enabled;
        Ok(())
    }

    /// Applies a partial update to the in-memory provider with the given id. Validation runs
    /// before any field is changed, so a failed update leaves the provider untouched. Errors
    /// when the id is unknown.
    pub fn update_provider_fields(
        &mut self,
        id: &str,
        update: &ProviderFieldsUpdate,
    ) -> Result<()> {
        let p = self
            .providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| MehError::Config(format!("Unknown provider: {id}")))?;
        update_provider(p, update)
    }

    /// Removes the in-memory provider with the given id and returns it. If `general.default_provider`
    /// or the provider part of `general.default_model` referenced it, those are cleared.
    /// Errors when the id is unknown.
    pub fn remove_provider(&mut self, id: &str) -> Result<ProviderConfig> {
        let i = self
            .providers
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| MehError::Config(format!("Unknown provider: {id}")))?;
        let p = self.providers.remove(i);
        if self.general.default_provider.as_deref() == Some(id) {
            self.general.default_provider = None;
        }
        if self
            .general
            .default_model
            .as_deref()
            .and_then(ModelRef::parse)
            .is_some_and(|m| m.provider_id == id)
        {
            self.general.default_model = None;
        }
        Ok(p)
    }

    /// Applies a [`ProviderChange`] to the in-memory configuration. Errors as the matching
    /// single-purpose method does.
    pub fn apply_provider_change(&mut self, change: &ProviderChange) -> Result<()> {
        match change {
            ProviderChange::SetEnabled { id, enabled } => self.set_provider_enabled(id, *enabled),
            ProviderChange::Update { id, fields } => self.update_provider_fields(id, fields),
            ProviderChange::Remove { id } => self.remove_provider(id).map(|_| ()),
        }
    }
}

/// Partial update for a provider. `None` leaves a field unchanged. For the nullable fields,
/// `Some(None)` or `Some("")` (after trimming) clears the value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderFieldsUpdate {
    /// New display name. Must be non-empty after trimming.
    pub display_name: Option<String>,
    /// New base URL. Must start with `http://` or `https://` and must not contain `@`, `?` or `#`.
    pub base_url: Option<Option<String>>,
    /// New per-provider default model id.
    pub default_model: Option<Option<String>>,
}

/// A single provider mutation that can be applied in memory or persisted to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderChange {
    /// Enables or disables the provider `id`.
    SetEnabled {
        /// Provider id.
        id: String,
        /// Whether the provider should be enabled.
        enabled: bool,
    },
    /// Applies a partial field update to the provider `id`.
    Update {
        /// Provider id.
        id: String,
        /// Fields to change.
        fields: ProviderFieldsUpdate,
    },
    /// Removes the provider `id` and any defaults that reference it.
    Remove {
        /// Provider id.
        id: String,
    },
}

fn update_provider(p: &mut ProviderConfig, u: &ProviderFieldsUpdate) -> Result<()> {
    let mut next = p.clone();
    if let Some(v) = &u.display_name {
        let v = v.trim();
        if v.is_empty() {
            return Err(MehError::Config("Display name must not be empty".into()));
        }
        next.display_name = v.into();
    }
    if let Some(v) = &u.base_url {
        let v = v.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if v.is_some_and(|s| {
            !(s.starts_with("http://") || s.starts_with("https://")) || s.contains(['@', '?', '#'])
        }) {
            return Err(MehError::Config("Invalid base_url".into()));
        }
        next.base_url = v.map(str::to_string);
    }
    if let Some(v) = &u.default_model {
        next.default_model = v
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    *p = next;
    Ok(())
}

/// Resolves the config file path for `scope`. `Global` returns `global_config_path` unchanged;
/// `Project` returns `<project_root>/.meh/config.toml`. Errors when the project scope is
/// requested without a project root.
pub fn scope_config_path(
    global_config_path: &Path,
    project_root: Option<&Path>,
    scope: ConfigScope,
) -> Result<PathBuf> {
    match scope {
        ConfigScope::Global => Ok(global_config_path.to_path_buf()),
        ConfigScope::Project => project_root
            .map(|p| p.join(".meh/config.toml"))
            .ok_or_else(|| MehError::Config("Project root required".into())),
    }
}

pub(crate) fn read_table(path: &Path) -> Result<Option<toml::Table>> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            Ok(Some(toml::from_str(&raw).map_err(|e| {
                config_error(&path.display().to_string(), &e)
            })?))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn write_table(path: &Path, table: &toml::Table) -> Result<()> {
    let raw = toml::to_string_pretty(table).map_err(|e| MehError::Config(e.to_string()))?;
    let mut file = new_tempfile(path)?;
    file.write_all(raw.as_bytes())?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Validates `raw` for `key` against `effective` and persists it into the config file for
/// `scope`, creating the file if needed. Only that one key is written, so the file stays
/// sparse; other sections and `[[providers]]` entries are preserved. An empty optional value
/// removes the key instead. Returns the canonical stored value. Errors when the project scope
/// has no project root or the value is invalid.
pub fn save_setting_to_scope(
    effective: &AppConfig,
    global_config_path: &Path,
    project_root: Option<&Path>,
    scope: ConfigScope,
    key: &str,
    raw: &str,
) -> Result<String> {
    let s = spec(key)?;
    let mut copy = effective.clone();
    let value = copy.set_setting(key, raw)?;
    let path = scope_config_path(global_config_path, project_root, scope)?;
    if matches!(s.kind, OptionalString) && value.is_empty() {
        reset_setting_in_scope(global_config_path, project_root, scope, key)?;
        return Ok(value);
    }
    let mut table = read_table(&path)?.unwrap_or_default();
    let section = table
        .entry(s.category.section())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| MehError::Config("Setting section is not a table".into()))?;
    let v = match s.kind {
        Bool => toml::Value::Boolean(value == "true"),
        Integer { .. } => toml::Value::Integer(value.parse().unwrap()),
        StringList => toml::Value::Array(
            value
                .split(',')
                .map(|v| toml::Value::String(v.to_string()))
                .collect(),
        ),
        _ => toml::Value::String(value.clone()),
    };
    section.insert(s.field().into(), v);
    write_table(&path, &table)?;
    Ok(value)
}

/// Removes `key` from the config file for `scope`, dropping its section when that leaves the
/// section empty. A missing file or a key that is not present is a no-op, and no file is created.
/// Errors when the project scope has no project root or the key is unknown.
pub fn reset_setting_in_scope(
    global_config_path: &Path,
    project_root: Option<&Path>,
    scope: ConfigScope,
    key: &str,
) -> Result<()> {
    let s = spec(key)?;
    let path = scope_config_path(global_config_path, project_root, scope)?;
    let Some(mut table) = read_table(&path)? else {
        return Ok(());
    };
    if let Some(section) = table.get_mut(s.category.section()) {
        let section = section
            .as_table_mut()
            .ok_or_else(|| MehError::Config("Setting section is not a table".into()))?;
        if section.remove(s.field()).is_none() {
            return Ok(());
        }
        if section.is_empty() {
            table.remove(s.category.section());
        }
        write_table(&path, &table)?;
    }
    Ok(())
}

/// Applies a [`ProviderChange`] to the config files on disk. Both the global file and, when
/// `project_root` is given, the project's `.meh/config.toml` are inspected. Each file that
/// defines the provider is updated, and a `Remove` also clears `general.default_provider` and
/// `general.default_model` in any file that references it. Only files that change are written,
/// and writes happen after every file has been processed, so a validation error leaves all files
/// byte-identical. Errors when the provider is not found in any file.
pub fn apply_provider_change(
    global_config_path: &Path,
    project_root: Option<&Path>,
    change: &ProviderChange,
) -> Result<()> {
    let id = match change {
        ProviderChange::SetEnabled { id, .. }
        | ProviderChange::Update { id, .. }
        | ProviderChange::Remove { id } => id,
    };
    let mut paths = vec![global_config_path.to_path_buf()];
    if let Some(root) = project_root {
        let p = root.join(".meh/config.toml");
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    let mut files = Vec::new();
    let mut found = false;
    for path in paths {
        let Some(mut table) = read_table(&path)? else {
            continue;
        };
        let mut changed = false;
        if let Some(providers) = table.get_mut("providers") {
            let array = providers
                .as_array_mut()
                .ok_or_else(|| MehError::Config("providers must be an array".into()))?;
            for i in (0..array.len()).rev() {
                if array[i].get("id").and_then(toml::Value::as_str) == Some(id) {
                    found = true;
                    changed = true;
                    match change {
                        ProviderChange::Remove { .. } => {
                            array.remove(i);
                        }
                        ProviderChange::SetEnabled { enabled, .. } => {
                            array[i]
                                .as_table_mut()
                                .ok_or_else(|| MehError::Config("Invalid provider".into()))?
                                .insert("enabled".into(), toml::Value::Boolean(*enabled));
                        }
                        ProviderChange::Update { fields, .. } => {
                            let mut p: ProviderConfig = array[i]
                                .clone()
                                .try_into()
                                .map_err(|e: toml::de::Error| config_error("provider", &e))?;
                            update_provider(&mut p, fields)?;
                            let t = array[i].as_table_mut().unwrap();
                            if fields.display_name.is_some() {
                                t.insert(
                                    "display_name".into(),
                                    toml::Value::String(p.display_name),
                                );
                            }
                            for (key, val, update) in [
                                ("base_url", p.base_url, &fields.base_url),
                                ("default_model", p.default_model, &fields.default_model),
                            ] {
                                if update.is_some() {
                                    if let Some(v) = val {
                                        t.insert(key.into(), toml::Value::String(v));
                                    } else {
                                        t.remove(key);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if matches!(change, ProviderChange::Remove { .. }) {
            if let Some(g) = table.get_mut("general").and_then(toml::Value::as_table_mut) {
                if g.get("default_provider").and_then(toml::Value::as_str) == Some(id) {
                    g.remove("default_provider");
                    changed = true;
                }
                if g.get("default_model")
                    .and_then(toml::Value::as_str)
                    .and_then(ModelRef::parse)
                    .is_some_and(|m| m.provider_id == *id)
                {
                    g.remove("default_model");
                    changed = true;
                }
            }
        }
        if changed {
            files.push((path, table));
        }
    }
    if !found {
        return Err(MehError::Config(format!("Unknown provider: {id}")));
    }
    for (path, table) in files {
        write_table(&path, &table)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_validation_and_sparse_persistence() {
        assert_eq!(setting_specs().len(), 30);
        assert_eq!(
            find_setting(" NEWLINE ").unwrap().key,
            "keybindings.newline"
        );
        assert!(find_setting("unknown").is_none());
        let mut config = AppConfig::default();
        assert_eq!(
            config.set_setting("startup_usage_check", "OFF").unwrap(),
            "false"
        );
        assert!(config.set_setting("startup_usage_check", "maybe").is_err());
        assert!(config.set_setting("heartbeat_interval_secs", "0").is_err());
        assert!(config.set_setting("newline", "bad").is_err());
        assert!(config.set_setting("default_provider", "missing").is_err());
        assert!(config
            .set_setting("default_model", "missing:model")
            .is_err());
        config.reset_setting("startup_usage_check").unwrap();
        assert_eq!(config.get_setting("startup_usage_check").unwrap(), "true");
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.toml");
        let project = dir.path().join("project");
        save_setting_to_scope(
            &config,
            &global,
            Some(&project),
            ConfigScope::Project,
            "heartbeat_interval_secs",
            "12",
        )
        .unwrap();
        let path = project.join(".meh/config.toml");
        let table = read_table(&path).unwrap().unwrap();
        assert_eq!(table.len(), 1);
        assert_eq!(table["sessions"].as_table().unwrap().len(), 1);
        assert_eq!(
            table["sessions"]["heartbeat_interval_secs"].as_integer(),
            Some(12)
        );
        reset_setting_in_scope(
            &global,
            Some(&project),
            ConfigScope::Project,
            "heartbeat_interval_secs",
        )
        .unwrap();
        assert!(read_table(&path).unwrap().unwrap().is_empty());
        assert!(scope_config_path(&global, None, ConfigScope::Project).is_err());
    }
    #[test]
    fn provider_changes_preserve_other_data() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.toml");
        fs::write(&global, "[general]\ndefault_provider = 'p'\ndefault_model = 'p:m'\nstartup_usage_check = false\n[[providers]]\nid = 'p'\ndisplay_name = 'P'\nkind = 'codex_cli'\n").unwrap();
        let mut config = AppConfig::load_from_path(&global).unwrap();
        config.set_provider_enabled("p", false).unwrap();
        assert!(!config.providers[0].enabled);
        assert!(config
            .update_provider_fields(
                "p",
                &ProviderFieldsUpdate {
                    display_name: Some(" ".into()),
                    ..Default::default()
                }
            )
            .is_err());
        let change = ProviderChange::Update {
            id: "p".into(),
            fields: ProviderFieldsUpdate {
                display_name: Some("New".into()),
                ..Default::default()
            },
        };
        apply_provider_change(&global, None, &change).unwrap();
        assert_eq!(
            read_table(&global).unwrap().unwrap()["providers"][0]["display_name"].as_str(),
            Some("New")
        );
        let remove = ProviderChange::Remove { id: "p".into() };
        config.apply_provider_change(&remove).unwrap();
        assert!(config.general.default_provider.is_none());
        assert!(config.general.default_model.is_none());
        apply_provider_change(&global, None, &remove).unwrap();
        let t = read_table(&global).unwrap().unwrap();
        assert_eq!(t["general"]["startup_usage_check"].as_bool(), Some(false));
        assert!(t["general"].get("default_provider").is_none());
        assert!(apply_provider_change(&global, None, &remove).is_err());
    }

    fn provider(id: &str) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            display_name: id.to_uppercase(),
            kind: meh_core::ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::ApiKey,
            reset_ticket_supported: false,
        }
    }

    fn table(path: &Path) -> toml::Table {
        read_table(path).unwrap().unwrap()
    }

    #[test]
    fn registry_has_18_unique_keys_in_category_order() {
        let specs = setting_specs();
        assert_eq!(specs.len(), 30);
        assert_eq!(AppConfig::setting_specs().len(), 30);

        let mut keys: Vec<_> = specs.iter().map(|s| s.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 30, "keys must be unique");

        let mut runs = Vec::new();
        for s in specs {
            if runs.last() != Some(&s.category) {
                runs.push(s.category);
            }
        }
        assert_eq!(runs, SettingCategory::ALL);

        let counts: Vec<_> = SettingCategory::ALL
            .iter()
            .map(|c| specs.iter().filter(|s| s.category == *c).count())
            .collect();
        assert_eq!(counts, [10, 2, 4, 2, 3, 9]);

        for s in specs {
            assert_eq!(s.key.split_once('.').unwrap().0, s.category.section());
        }
    }

    #[test]
    fn every_registered_key_reads_its_default_and_accepts_it_back() {
        for spec in setting_specs() {
            let mut config = AppConfig::default();
            assert_eq!(
                config.get_setting(spec.key).unwrap(),
                spec.default_value(),
                "{}",
                spec.key
            );
            let stored = config.set_setting(spec.key, &spec.default_value());
            assert!(stored.is_ok(), "{}: {stored:?}", spec.key);
            assert_eq!(find_setting(spec.key), Some(spec));
            assert_eq!(find_setting(spec.field()), Some(spec));
        }

        let defaults = AppConfig::default();
        assert_eq!(
            defaults
                .get_setting("general.default_permission_mode")
                .unwrap(),
            "ask"
        );
        assert_eq!(
            defaults
                .get_setting("general.live_recovery_polling_secs")
                .unwrap(),
            "30"
        );
        assert_eq!(
            defaults
                .get_setting("general.config_watch_interval_secs")
                .unwrap(),
            "15"
        );
        assert_eq!(
            defaults
                .get_setting("sessions.heartbeat_interval_secs")
                .unwrap(),
            "5"
        );
        assert_eq!(
            defaults
                .get_setting("orchestration.max_parallel_subagents")
                .unwrap(),
            "4"
        );
        assert_eq!(
            defaults.get_setting("keybindings.newline").unwrap(),
            "alt+enter"
        );
        assert_eq!(
            defaults.get_setting("keybindings.steer_send").unwrap(),
            "ctrl+s"
        );
        assert_eq!(defaults.get_setting("general.default_model").unwrap(), "");
    }

    #[test]
    fn bool_settings_accept_case_insensitive_aliases() {
        let key = "general.startup_usage_check";
        let mut config = AppConfig::default();
        for raw in ["false", "off", "NO", "0", " Off "] {
            assert_eq!(config.set_setting(key, raw).unwrap(), "false", "{raw}");
            assert!(!config.general.startup_usage_check);
        }
        for raw in ["true", "On", "YES", "1", " tRuE "] {
            assert_eq!(config.set_setting(key, raw).unwrap(), "true", "{raw}");
            assert!(config.general.startup_usage_check);
        }
        for raw in ["", "2", "maybe", "enabled", "truee"] {
            assert!(config.set_setting(key, raw).is_err(), "{raw}");
        }
        assert!(
            config.general.startup_usage_check,
            "rejected input must not change the value"
        );
    }

    #[test]
    fn integer_settings_enforce_inclusive_bounds() {
        let mut config = AppConfig::default();
        assert_eq!(
            config
                .set_setting("config_watch_interval_secs", "0")
                .unwrap(),
            "0"
        );
        assert_eq!(
            config.get_setting("config_watch_interval_secs").unwrap(),
            "0"
        );
        assert_eq!(
            config
                .set_setting("config_watch_interval_secs", "3600")
                .unwrap(),
            "3600"
        );
        assert!(config
            .set_setting("config_watch_interval_secs", "3601")
            .is_err());
        assert!(config
            .set_setting("config_watch_interval_secs", "-1")
            .is_err());
        assert!(config
            .set_setting("config_watch_interval_secs", "1.5")
            .is_err());
        assert_eq!(config.general.config_watch_interval_secs, 3600);

        assert!(config.set_setting("max_parallel_subagents", "0").is_err());
        assert_eq!(
            config.set_setting("max_parallel_subagents", "64").unwrap(),
            "64"
        );
        assert!(config.set_setting("max_parallel_subagents", "65").is_err());
        assert_eq!(config.orchestration.max_parallel_subagents, 64);
    }

    #[test]
    fn permission_mode_aliases_normalize_and_drive_effective_policy() {
        let key = "general.default_permission_mode";
        let mut config = AppConfig::default();

        assert_eq!(
            config.set_setting(key, "auto-approve").unwrap(),
            "auto_approve"
        );
        assert_eq!(config.get_setting(key).unwrap(), "auto_approve");
        assert_eq!(config.permissions.mode, PermissionMode::AutoApprove);
        assert_eq!(
            config.effective_permissions().mode,
            PermissionMode::AutoApprove
        );

        assert_eq!(config.set_setting(key, "PLAN").unwrap(), "plan");
        assert_eq!(config.effective_permissions().mode, PermissionMode::Ask);
        assert!(
            config.effective_permissions().external_tools == meh_core::ToolPermissionOverride::Deny
        );

        assert_eq!(config.set_setting(key, "Full-Auto").unwrap(), "full_access");
        assert_eq!(
            config.effective_permissions().mode,
            PermissionMode::FullAccess
        );

        assert_eq!(config.set_setting(key, "ask_me").unwrap(), "ask");
        assert_eq!(config.effective_permissions().mode, PermissionMode::Ask);
        assert!(config.set_setting(key, "yolo").is_err());
        assert_eq!(config.get_setting(key).unwrap(), "ask");
    }

    #[test]
    fn keybinding_enums_store_canonical_lowercase() {
        let mut config = AppConfig::default();
        assert_eq!(
            config
                .set_setting("keybindings.newline", "  Shift+Enter ")
                .unwrap(),
            "shift+enter"
        );
        assert_eq!(config.set_setting("newline", "CTRL+J").unwrap(), "ctrl+j");
        assert_eq!(config.keybindings.newline, "ctrl+j");
        assert!(config.set_setting("newline", "ctrl+s").is_err());

        assert_eq!(
            config.set_setting("steer_send", "CTRL+S").unwrap(),
            "ctrl+s"
        );
        assert_eq!(config.set_setting("steer_send", "Alt+S").unwrap(), "alt+s");
        assert!(config.set_setting("steer_send", "alt+enter").is_err());
        assert_eq!(config.keybindings.steer_send, "alt+s");

        let newline = find_setting("newline").unwrap().choices();
        assert_eq!(
            newline,
            ["alt+enter", "shift+enter", "ctrl+enter", "ctrl+j"]
        );
        assert!(newline.iter().all(|c| is_valid_newline_binding(c)));
        let steer = find_setting("steer_send").unwrap().choices();
        assert!(steer.iter().all(|c| is_valid_steer_binding(c)));
    }

    #[test]
    fn default_model_requires_configured_provider_and_unset_clears() {
        let mut config = AppConfig::default();
        config.providers.push(provider("p"));

        assert_eq!(
            config.set_setting("default_model", " p : gpt-4o ").unwrap(),
            "p:gpt-4o"
        );
        assert_eq!(config.general.default_model.as_deref(), Some("p:gpt-4o"));
        assert_eq!(
            config.set_setting("default_model", "p:llama3:8b").unwrap(),
            "p:llama3:8b"
        );
        assert_eq!(
            config.active_model_ref().unwrap(),
            ModelRef::new("p", "llama3:8b")
        );
        assert!(config.set_setting("default_model", "q:model").is_err());
        assert!(config.set_setting("default_model", "p:").is_err());
        assert!(config.set_setting("default_model", "no-colon").is_err());
        assert_eq!(config.get_setting("default_model").unwrap(), "p:llama3:8b");

        for raw in ["", "  ", "unset", "NONE"] {
            config.set_setting("default_model", "p:m").unwrap();
            assert_eq!(
                config.set_setting("default_model", raw).unwrap(),
                "",
                "{raw:?}"
            );
            assert_eq!(config.get_setting("default_model").unwrap(), "");
            assert!(config.general.default_model.is_none());
        }

        assert_eq!(config.set_setting("default_provider", "p").unwrap(), "p");
        assert!(config.set_setting("default_provider", "missing").is_err());
        assert_eq!(config.set_setting("default_provider", "unset").unwrap(), "");
        assert!(config.general.default_provider.is_none());
    }

    #[test]
    fn save_to_global_scope_writes_native_toml_types_sparsely() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let effective = AppConfig::default();

        assert_eq!(
            save_setting_to_scope(
                &effective,
                &global,
                None,
                ConfigScope::Global,
                "max_parallel_subagents",
                "8"
            )
            .unwrap(),
            "8"
        );
        assert_eq!(
            save_setting_to_scope(
                &effective,
                &global,
                None,
                ConfigScope::Global,
                "startup_usage_check",
                "off"
            )
            .unwrap(),
            "false"
        );
        assert_eq!(
            save_setting_to_scope(
                &effective,
                &global,
                None,
                ConfigScope::Global,
                "keybindings.newline",
                "CTRL+J"
            )
            .unwrap(),
            "ctrl+j"
        );

        let t = table(&global);
        assert_eq!(t.len(), 3, "{t:?}");
        assert_eq!(
            t["orchestration"]["max_parallel_subagents"].as_integer(),
            Some(8)
        );
        assert_eq!(t["general"]["startup_usage_check"].as_bool(), Some(false));
        assert_eq!(t["keybindings"]["newline"].as_str(), Some("ctrl+j"));
        assert_eq!(
            AppConfig::load_merged_from_file(&global, None)
                .unwrap()
                .orchestration
                .max_parallel_subagents,
            8
        );
    }

    #[test]
    fn project_scope_without_root_errors_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let effective = AppConfig::default();

        assert!(save_setting_to_scope(
            &effective,
            &global,
            None,
            ConfigScope::Project,
            "startup_usage_check",
            "false"
        )
        .is_err());
        assert!(save_setting_to_scope(
            &effective,
            &global,
            None,
            ConfigScope::Project,
            "default_model",
            ""
        )
        .is_err());
        assert!(
            reset_setting_in_scope(&global, None, ConfigScope::Project, "startup_usage_check")
                .is_err()
        );
        assert!(!global.exists());
        assert!(!dir.path().join(".meh").exists());
    }

    #[test]
    fn global_save_preserves_unrelated_sections_and_providers() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        fs::write(
            &global,
            "[general]\ndefault_provider = \"p\"\nstartup_usage_check = true\n\n[theme]\nhue = 210\n\n[[providers]]\nid = \"p\"\ndisplay_name = \"P\"\nkind = \"open_ai_compat\"\nbase_url = \"https://example.com/v1\"\n\n[[providers]]\nid = \"q\"\ndisplay_name = \"Q\"\nkind = \"claude_cli\"\nenabled = false\n",
        )
        .unwrap();
        let before = table(&global);
        let effective = AppConfig::load_merged_from_file(&global, None).unwrap();

        save_setting_to_scope(
            &effective,
            &global,
            None,
            ConfigScope::Global,
            "live_recovery_polling_secs",
            "5",
        )
        .unwrap();

        let after = table(&global);
        assert_eq!(
            after["general"]["live_recovery_polling_secs"].as_integer(),
            Some(5)
        );
        assert_eq!(after["general"]["default_provider"].as_str(), Some("p"));
        assert_eq!(
            after["general"]["startup_usage_check"].as_bool(),
            Some(true)
        );
        assert_eq!(after["theme"], before["theme"]);
        assert_eq!(after["providers"], before["providers"]);
        assert_eq!(after["providers"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn saving_empty_optional_removes_only_that_key_in_scope() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.toml");
        let root = dir.path().join("repo");
        let path = root.join(".meh/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&global, "[general]\ndefault_model = \"p:g\"\n").unwrap();
        fs::write(
            &path,
            "[general]\ndefault_model = \"p:m\"\nstartup_usage_check = false\n",
        )
        .unwrap();
        let effective = AppConfig::default();

        assert_eq!(
            save_setting_to_scope(
                &effective,
                &global,
                Some(&root),
                ConfigScope::Project,
                "default_model",
                ""
            )
            .unwrap(),
            ""
        );
        let t = table(&path);
        assert!(t["general"].get("default_model").is_none());
        assert_eq!(t["general"]["startup_usage_check"].as_bool(), Some(false));
        assert_eq!(
            table(&global)["general"]["default_model"].as_str(),
            Some("p:g")
        );
    }

    #[test]
    fn reset_in_scope_removes_key_and_empty_section_only() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.toml");
        let project = dir.path().join("repo");
        let path = project.join(".meh/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        fs::write(&path, "[sessions]\nheartbeat_interval_secs = 9\n").unwrap();
        reset_setting_in_scope(
            &global,
            Some(&project),
            ConfigScope::Project,
            "heartbeat_interval_secs",
        )
        .unwrap();
        assert!(table(&path).is_empty());

        fs::write(
            &path,
            "[sessions]\nheartbeat_interval_secs = 9\nenable_cross_session_ipc = false\n",
        )
        .unwrap();
        reset_setting_in_scope(
            &global,
            Some(&project),
            ConfigScope::Project,
            "sessions.heartbeat_interval_secs",
        )
        .unwrap();
        let t = table(&path);
        assert_eq!(t["sessions"].as_table().unwrap().len(), 1);
        assert_eq!(
            t["sessions"]["enable_cross_session_ipc"].as_bool(),
            Some(false)
        );
        assert!(t["sessions"].get("heartbeat_interval_secs").is_none());

        let raw = "[sessions]\nenable_cross_session_ipc = false\n";
        fs::write(&path, raw).unwrap();
        reset_setting_in_scope(
            &global,
            Some(&project),
            ConfigScope::Project,
            "heartbeat_interval_secs",
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);

        assert!(reset_setting_in_scope(&global, None, ConfigScope::Global, "nope").is_err());
    }

    #[test]
    fn reset_in_missing_files_is_noop_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing_global = dir.path().join("missing/config.toml");
        reset_setting_in_scope(
            &missing_global,
            None,
            ConfigScope::Global,
            "startup_usage_check",
        )
        .unwrap();
        assert!(!missing_global.exists());
        assert!(!missing_global.parent().unwrap().exists());

        let missing_root = dir.path().join("no-project");
        reset_setting_in_scope(
            &dir.path().join("global.toml"),
            Some(&missing_root),
            ConfigScope::Project,
            "heartbeat_interval_secs",
        )
        .unwrap();
        assert!(!missing_root.exists());
    }

    #[test]
    fn scope_config_path_resolves_per_scope() {
        let global = Path::new("/home/user/.meh/config.toml");
        let root = Path::new("/repo");
        assert_eq!(
            scope_config_path(global, Some(root), ConfigScope::Global)
                .unwrap()
                .as_path(),
            global
        );
        assert_eq!(
            scope_config_path(global, Some(root), ConfigScope::Project)
                .unwrap()
                .as_path(),
            Path::new("/repo/.meh/config.toml")
        );
        assert!(scope_config_path(global, None, ConfigScope::Project).is_err());
        assert_eq!(ConfigScope::default(), ConfigScope::Global);
        assert_eq!(ConfigScope::Global.toggle(), ConfigScope::Project);
        assert_eq!(ConfigScope::Project.toggle(), ConfigScope::Global);
        assert_eq!(ConfigScope::Project.label(), "project");
    }

    #[test]
    fn file_provider_change_only_rewrites_files_defining_the_provider() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let root = dir.path().join("repo");
        let project_path = root.join(".meh/config.toml");
        fs::create_dir_all(project_path.parent().unwrap()).unwrap();

        let global_raw = "[general]\nstartup_usage_check = false\n";
        fs::write(&global, global_raw).unwrap();
        fs::write(
            &project_path,
            "[[providers]]\nid = \"local\"\ndisplay_name = \"Local\"\nkind = \"custom_cli\"\ncommand = \"tool\"\n",
        )
        .unwrap();

        apply_provider_change(
            &global,
            Some(&root),
            &ProviderChange::SetEnabled {
                id: "local".into(),
                enabled: false,
            },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&global).unwrap(), global_raw);
        let t = table(&project_path);
        assert_eq!(t["providers"][0]["enabled"].as_bool(), Some(false));
        assert_eq!(t["providers"][0]["command"].as_str(), Some("tool"));
        assert!(apply_provider_change(
            &global,
            None,
            &ProviderChange::SetEnabled {
                id: "local".into(),
                enabled: true,
            },
        )
        .is_err());

        fs::write(
            &global,
            "[[providers]]\nid = \"shared\"\ndisplay_name = \"G\"\nkind = \"open_ai_compat\"\n",
        )
        .unwrap();
        fs::write(
            &project_path,
            "[[providers]]\nid = \"shared\"\ndisplay_name = \"P\"\nkind = \"open_ai_compat\"\n",
        )
        .unwrap();
        apply_provider_change(
            &global,
            Some(&root),
            &ProviderChange::Update {
                id: "shared".into(),
                fields: ProviderFieldsUpdate {
                    display_name: Some("New".into()),
                    base_url: Some(Some("https://new.example/v1".into())),
                    ..Default::default()
                },
            },
        )
        .unwrap();
        for path in [&global, &project_path] {
            let t = table(path);
            assert_eq!(t["providers"][0]["display_name"].as_str(), Some("New"));
            assert_eq!(
                t["providers"][0]["base_url"].as_str(),
                Some("https://new.example/v1")
            );
        }

        let before_global = fs::read(&global).unwrap();
        let before_project = fs::read(&project_path).unwrap();
        assert!(apply_provider_change(
            &global,
            Some(&root),
            &ProviderChange::SetEnabled {
                id: "nope".into(),
                enabled: true,
            },
        )
        .is_err());
        assert!(apply_provider_change(
            &global,
            Some(&root),
            &ProviderChange::Remove { id: "nope".into() },
        )
        .is_err());
        assert_eq!(fs::read(&global).unwrap(), before_global);
        assert_eq!(fs::read(&project_path).unwrap(), before_project);
    }

    #[test]
    fn invalid_provider_update_leaves_every_file_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let root = dir.path().join("repo");
        let project_path = root.join(".meh/config.toml");
        fs::create_dir_all(project_path.parent().unwrap()).unwrap();
        fs::write(
            &global,
            "[[providers]]\nid = \"shared\"\ndisplay_name = \"G\"\nkind = \"open_ai_compat\"\n",
        )
        .unwrap();
        let project_raw = "[general]\nstartup_usage_check = false\n[[providers]]\nid = \"shared\"\ndisplay_name = \"P\"\nkind = \"open_ai_compat\"\n";
        fs::write(&project_path, project_raw).unwrap();
        let before = fs::read(&global).unwrap();

        for fields in [
            ProviderFieldsUpdate {
                base_url: Some(Some("ftp://bad".into())),
                ..Default::default()
            },
            ProviderFieldsUpdate {
                base_url: Some(Some("https://user@host/v1".into())),
                ..Default::default()
            },
            ProviderFieldsUpdate {
                display_name: Some("  ".into()),
                ..Default::default()
            },
        ] {
            let change = ProviderChange::Update {
                id: "shared".into(),
                fields,
            };
            assert!(apply_provider_change(&global, Some(&root), &change).is_err());
            assert_eq!(fs::read(&global).unwrap(), before);
            assert_eq!(fs::read_to_string(&project_path).unwrap(), project_raw);
        }

        // A project-file failure after the global file was processed must not write either.
        fs::write(
            &project_path,
            "[[providers]]\nid = \"shared\"\ndisplay_name = \"P\"\n",
        )
        .unwrap();
        let broken_project = fs::read(&project_path).unwrap();
        assert!(apply_provider_change(
            &global,
            Some(&root),
            &ProviderChange::Update {
                id: "shared".into(),
                fields: ProviderFieldsUpdate {
                    display_name: Some("New".into()),
                    ..Default::default()
                },
            },
        )
        .is_err());
        assert_eq!(fs::read(&global).unwrap(), before);
        assert_eq!(fs::read(&project_path).unwrap(), broken_project);
    }

    #[test]
    fn file_remove_clears_default_references_only_where_they_exist() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let root = dir.path().join("repo");
        let project_path = root.join(".meh/config.toml");
        fs::create_dir_all(project_path.parent().unwrap()).unwrap();

        let global_raw = "[general]\nstartup_usage_check = true\n";
        fs::write(&global, global_raw).unwrap();
        fs::write(
            &project_path,
            "[general]\ndefault_provider = \"p\"\ndefault_model = \"p:m\"\nstartup_usage_check = false\n\n[[providers]]\nid = \"p\"\ndisplay_name = \"P\"\nkind = \"open_ai_compat\"\n",
        )
        .unwrap();

        apply_provider_change(
            &global,
            Some(&root),
            &ProviderChange::Remove { id: "p".into() },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&global).unwrap(), global_raw);
        let t = table(&project_path);
        assert!(t["general"].get("default_provider").is_none());
        assert!(t["general"].get("default_model").is_none());
        assert_eq!(t["general"]["startup_usage_check"].as_bool(), Some(false));
        assert!(t
            .get("providers")
            .and_then(toml::Value::as_array)
            .is_none_or(|a| a.is_empty()));

        fs::write(
            &global,
            "[general]\ndefault_provider = \"p\"\ndefault_model = \"other:m\"\n\n[[providers]]\nid = \"p\"\ndisplay_name = \"P\"\nkind = \"open_ai_compat\"\n\n[[providers]]\nid = \"other\"\ndisplay_name = \"O\"\nkind = \"open_ai_compat\"\n",
        )
        .unwrap();
        fs::remove_file(&project_path).unwrap();
        apply_provider_change(&global, None, &ProviderChange::Remove { id: "p".into() }).unwrap();
        let t = table(&global);
        assert!(t["general"].get("default_provider").is_none());
        assert_eq!(t["general"]["default_model"].as_str(), Some("other:m"));
        assert_eq!(t["providers"].as_array().unwrap().len(), 1);
        assert_eq!(t["providers"][0]["id"].as_str(), Some("other"));
    }

    #[test]
    fn in_memory_provider_updates_validate_and_clear_nullable_fields() {
        let mut config = AppConfig::default();
        let mut p = provider("p");
        p.base_url = Some("https://a.example".into());
        p.default_model = Some("m".into());
        config.providers.push(p);

        for name in ["", "   "] {
            assert!(config
                .update_provider_fields(
                    "p",
                    &ProviderFieldsUpdate {
                        display_name: Some(name.into()),
                        ..Default::default()
                    }
                )
                .is_err());
        }
        assert_eq!(config.providers[0].display_name, "P");

        config
            .update_provider_fields(
                "p",
                &ProviderFieldsUpdate {
                    base_url: Some(None),
                    default_model: Some(Some(String::new())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(config.providers[0].base_url.is_none());
        assert!(config.providers[0].default_model.is_none());

        config
            .update_provider_fields(
                "p",
                &ProviderFieldsUpdate {
                    base_url: Some(Some(" https://keep.example/v1 ".into())),
                    default_model: Some(Some("  ".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            config.providers[0].base_url.as_deref(),
            Some("https://keep.example/v1")
        );
        assert!(config.providers[0].default_model.is_none());

        for bad in ["ftp://x", "https://u@h/v1", "https://h/?q=1", "https://h#f"] {
            assert!(config
                .update_provider_fields(
                    "p",
                    &ProviderFieldsUpdate {
                        display_name: Some("Changed".into()),
                        base_url: Some(Some(bad.into())),
                        ..Default::default()
                    }
                )
                .is_err());
            assert_eq!(
                config.providers[0].base_url.as_deref(),
                Some("https://keep.example/v1"),
                "{bad}"
            );
            assert_eq!(config.providers[0].display_name, "P", "{bad}");
        }

        config
            .update_provider_fields(
                "p",
                &ProviderFieldsUpdate {
                    base_url: Some(Some(String::new())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(config.providers[0].base_url.is_none());

        assert!(config
            .update_provider_fields("nope", &ProviderFieldsUpdate::default())
            .is_err());
        config.set_provider_enabled("p", false).unwrap();
        assert!(!config.providers[0].enabled);
        assert!(config.set_provider_enabled("nope", true).is_err());
    }

    #[test]
    fn in_memory_remove_clears_only_references_to_removed_provider() {
        let mut config = AppConfig::default();
        config.providers.push(provider("p"));
        config.providers.push(provider("other"));
        config.general.default_provider = Some("p".into());
        config.general.default_model = Some("other:m".into());

        let removed = config.remove_provider("p").unwrap();
        assert_eq!(removed.id, "p");
        assert!(config.general.default_provider.is_none());
        assert_eq!(config.general.default_model.as_deref(), Some("other:m"));
        assert_eq!(config.providers.len(), 1);
        assert!(config.remove_provider("p").is_err());
        assert_eq!(config.get_setting("default_model").unwrap(), "other:m");
    }

    /// Every `web_search.*` key: a non-default value, its read-back, and the reset value.
    const WEB_SEARCH_KEYS: [(&str, &str, &str, &str); 9] = [
        ("web_search.provider", "exa", "exa", "auto"),
        (
            "web_search.fallback_order",
            "exa,tavily",
            "exa,tavily",
            "rustxng,tavily,brave,exa,searxng,duckduckgo",
        ),
        (
            "web_search.rustxng_url",
            "https://search.local",
            "https://search.local",
            "http://127.0.0.1:29483",
        ),
        (
            "web_search.searxng_url",
            "https://searx.local",
            "https://searx.local",
            "",
        ),
        ("web_search.default_max_results", "9", "9", "5"),
        ("web_search.timeout_secs", "30", "30", "15"),
        ("web_search.default_language", "ja", "ja", ""),
        ("web_search.include_raw_content", "on", "true", "false"),
        ("web_search.auto_start_rustxng", "off", "false", "true"),
    ];

    #[test]
    fn web_search_keys_round_trip_through_get_set_and_reset() {
        assert_eq!(
            setting_specs()
                .iter()
                .filter(|s| s.category == SettingCategory::WebSearch)
                .count(),
            WEB_SEARCH_KEYS.len()
        );
        for (key, raw, stored, default) in WEB_SEARCH_KEYS {
            let mut config = AppConfig::default();
            assert_eq!(config.get_setting(key).unwrap(), default, "{key} default");
            assert_eq!(config.set_setting(key, raw).unwrap(), stored, "{key} set");
            assert_eq!(config.get_setting(key).unwrap(), stored, "{key} get");
            config.reset_setting(key).unwrap();
            assert_eq!(config.get_setting(key).unwrap(), default, "{key} reset");
            assert_eq!(config.web_search, AppConfig::default().web_search, "{key}");
        }
    }

    #[test]
    fn fallback_order_canonicalizes_trims_lowercases_and_dedups() {
        let mut config = AppConfig::default();
        assert_eq!(
            config
                .set_setting("web_search.fallback_order", " Tavily, brave ,tavily ")
                .unwrap(),
            "tavily,brave"
        );
        assert_eq!(
            config.get_setting("fallback_order").unwrap(),
            "tavily,brave"
        );
        assert_eq!(config.web_search.fallback_order, ["tavily", "brave"]);
    }

    #[test]
    fn fallback_order_rejects_bad_entries_and_leaves_config_unchanged() {
        let mut config = AppConfig::default();
        config
            .set_setting("web_search.fallback_order", "exa")
            .unwrap();
        let before = config.web_search.clone();
        for raw in ["auto", "bing", "", "tavily,,brave"] {
            assert!(
                config
                    .set_setting("web_search.fallback_order", raw)
                    .is_err(),
                "{raw:?} must be rejected"
            );
            assert_eq!(config.web_search, before, "{raw:?} changed the config");
        }
    }

    #[test]
    fn rustxng_url_requires_http_scheme_and_non_empty_value() {
        let mut config = AppConfig::default();
        let before = config.web_search.clone();
        assert!(config
            .set_setting("web_search.rustxng_url", "ftp://x")
            .is_err());
        assert!(config.set_setting("web_search.rustxng_url", "").is_err());
        assert_eq!(config.web_search, before);

        assert_eq!(
            config
                .set_setting("web_search.rustxng_url", "https://search.local")
                .unwrap(),
            "https://search.local"
        );
        assert_eq!(config.web_search.rustxng_url, "https://search.local");
    }

    #[test]
    fn searxng_url_is_optional_and_clears_with_none() {
        let mut config = AppConfig::default();
        assert_eq!(
            config
                .set_setting("web_search.searxng_url", "https://searx.local")
                .unwrap(),
            "https://searx.local"
        );
        assert_eq!(
            config.web_search.searxng_url.as_deref(),
            Some("https://searx.local")
        );

        assert_eq!(
            config
                .set_setting("web_search.searxng_url", "none")
                .unwrap(),
            ""
        );
        assert!(config.web_search.searxng_url.is_none());
        assert_eq!(config.get_setting("web_search.searxng_url").unwrap(), "");

        assert!(config.set_setting("web_search.searxng_url", "bad").is_err());
        assert!(config.web_search.searxng_url.is_none());
    }

    #[test]
    fn web_search_integer_settings_enforce_inclusive_bounds() {
        let mut config = AppConfig::default();
        for raw in ["0", "21"] {
            assert!(
                config
                    .set_setting("web_search.default_max_results", raw)
                    .is_err(),
                "max_results {raw}"
            );
        }
        for raw in ["0", "121"] {
            assert!(
                config.set_setting("web_search.timeout_secs", raw).is_err(),
                "timeout {raw}"
            );
        }
        assert_eq!(config.web_search.default_max_results, 5);
        assert_eq!(config.web_search.timeout_secs, 15);

        assert_eq!(
            config
                .set_setting("web_search.default_max_results", "20")
                .unwrap(),
            "20"
        );
        assert_eq!(
            config.set_setting("web_search.timeout_secs", "1").unwrap(),
            "1"
        );
        assert_eq!(config.web_search.default_max_results, 20);
        assert_eq!(config.web_search.timeout_secs, 1);
    }

    #[test]
    fn web_search_specs_resolve_by_full_key_and_bare_field() {
        let fallback = find_setting("fallback_order").unwrap();
        assert_eq!(fallback.key, "web_search.fallback_order");
        assert_eq!(fallback.kind, SettingKind::StringList);
        assert_eq!(find_setting("web_search.fallback_order").unwrap(), fallback);

        let rustxng = find_setting("rustxng_url").unwrap();
        assert_eq!(rustxng.key, "web_search.rustxng_url");
        assert_eq!(rustxng.kind, SettingKind::Text);
        assert_eq!(find_setting("WEB_SEARCH.RUSTXNG_URL").unwrap(), rustxng);

        assert_eq!(
            find_setting("searxng_url").unwrap().kind,
            SettingKind::OptionalString
        );
        assert_eq!(
            find_setting("web_search.provider").unwrap().kind,
            SettingKind::Enum(&[
                "auto",
                "rustxng",
                "tavily",
                "brave",
                "exa",
                "searxng",
                "duckduckgo"
            ])
        );
    }

    #[test]
    fn text_and_list_kinds_describe_their_value_domain() {
        assert_eq!(SettingKind::Text.describe(), "string");
        assert_eq!(SettingKind::StringList.describe(), "list");
        assert_eq!(SettingKind::OptionalString.describe(), "string?");
        assert_eq!(
            SettingKind::Integer { min: 1, max: 20 }.describe(),
            "integer 1..=20"
        );
    }

    #[test]
    fn save_to_scope_writes_fallback_order_as_a_toml_array() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("config.toml");
        let effective = AppConfig::default();

        assert_eq!(
            save_setting_to_scope(
                &effective,
                &global,
                None,
                ConfigScope::Global,
                "web_search.fallback_order",
                " Exa, TAVILY ",
            )
            .unwrap(),
            "exa,tavily"
        );

        let t = table(&global);
        assert_eq!(t.len(), 1, "{t:?}");
        assert_eq!(t["web_search"].as_table().unwrap().len(), 1, "{t:?}");
        let order = t["web_search"]["fallback_order"]
            .as_array()
            .expect("fallback_order must be stored as a TOML array");
        let names: Vec<_> = order.iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(names, ["exa", "tavily"]);

        let loaded = AppConfig::load_merged_from_file(&global, None).unwrap();
        assert_eq!(loaded.web_search.fallback_order, ["exa", "tavily"]);
        assert!(!dir.path().join(".meh").exists());
    }
}
