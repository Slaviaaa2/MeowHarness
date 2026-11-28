//! Non-interactive `meh config ...` and `meh providers ...` subcommands.
//!
//! Every command works on the two explicit files it is given: the global `config.toml` and the
//! project's `<cwd>/.meh/config.toml`. Nothing here reads or writes `~/.meh` unless the caller
//! passes that path. Each entry point returns its report as a `String` (without a trailing
//! newline) so tests can assert on it; `main` prints the result.

use super::{ConfigCommand, ProvidersCommand};
use anyhow::{bail, ensure, Context, Result};
use meh_config::{
    apply_provider_change, find_setting, reset_setting_in_scope, save_setting_to_scope,
    scope_config_path, setting_specs, AppConfig, ConfigScope, ProviderChange, ProviderFieldsUpdate,
    SettingCategory, SettingSpec,
};
use std::fs;
use std::path::{Path, PathBuf};

/// Runs a `meh config` subcommand and returns its report.
///
/// `global` is the global `config.toml` path and `cwd` is the project root whose
/// `.meh/config.toml` is consulted or written.
pub fn dispatch(command: &ConfigCommand, global: &Path, cwd: &Path) -> Result<String> {
    match command {
        ConfigCommand::List { json } => list(*json, global, cwd),
        ConfigCommand::Get { key } => get(key, global, cwd),
        ConfigCommand::Set {
            key,
            value,
            project,
        } => set(key, value, scope_from(*project), global, cwd),
        ConfigCommand::Reset { key, project } => reset(key, scope_from(*project), global, cwd),
        ConfigCommand::Path => path_report(global, cwd),
        ConfigCommand::Validate => validate(global, cwd),
    }
}

/// Runs a `meh providers` subcommand that changes a provider and returns a one-line confirmation.
///
/// Changes are applied to every file that defines the provider, so a project override and the
/// global entry stay in sync. Refuses to remove a provider unless `yes` is set.
pub fn providers(cmd: &ProvidersCommand, global: &Path, cwd: &Path) -> Result<String> {
    let (change, message) = match cmd {
        ProvidersCommand::Enable { id } => (
            ProviderChange::SetEnabled {
                id: id.clone(),
                enabled: true,
            },
            format!("Provider {id} enabled."),
        ),
        ProvidersCommand::Disable { id } => (
            ProviderChange::SetEnabled {
                id: id.clone(),
                enabled: false,
            },
            format!("Provider {id} disabled."),
        ),
        ProvidersCommand::Remove { id, yes } => {
            if !*yes {
                bail!("Refusing to remove provider without --yes");
            }
            (
                ProviderChange::Remove { id: id.clone() },
                format!("Provider {id} removed."),
            )
        }
        ProvidersCommand::Set {
            id,
            display_name,
            base_url,
            default_model,
        } => {
            ensure!(
                display_name.is_some() || base_url.is_some() || default_model.is_some(),
                "providers set needs at least one of --display-name, --base-url, --default-model"
            );
            (
                ProviderChange::Update {
                    id: id.clone(),
                    fields: ProviderFieldsUpdate {
                        display_name: display_name.clone(),
                        base_url: base_url.as_deref().map(nullable),
                        default_model: default_model.as_deref().map(nullable),
                    },
                },
                format!("Provider {id} updated."),
            )
        }
    };
    apply_provider_change(global, Some(cwd), &change)?;
    Ok(message)
}

/// Maps a nullable CLI value to the update form: an empty (or whitespace-only) string clears the
/// field, anything else sets it.
fn nullable(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Lists the config file locations and whether each one exists yet.
fn path_report(global: &Path, cwd: &Path) -> Result<String> {
    let mut lines = Vec::new();
    for scope in [ConfigScope::Global, ConfigScope::Project] {
        let path = scope_config_path(global, Some(cwd), scope)?;
        let state = if path.exists() { "existing" } else { "missing" };
        lines.push(format!("{}: {} ({state})", scope.label(), path.display()));
    }
    Ok(lines.join("\n"))
}

/// Prints one setting's effective value. The raw string is returned so scripts can consume it.
fn get(key: &str, global: &Path, cwd: &Path) -> Result<String> {
    let spec = resolve_key(key)?;
    let config = AppConfig::load_merged_from_file(global, Some(cwd))?;
    Ok(config.get_setting(spec.key)?)
}

/// Writes one setting into the chosen scope and reports the canonical stored value.
fn set(key: &str, value: &str, scope: ConfigScope, global: &Path, cwd: &Path) -> Result<String> {
    let spec = resolve_key(key)?;
    let config = AppConfig::load_merged_from_file(global, Some(cwd))?;
    let stored = save_setting_to_scope(&config, global, Some(cwd), scope, spec.key, value)?;
    let path = scope_config_path(global, Some(cwd), scope)?;
    Ok(format!(
        "{} = {} ({})",
        spec.key,
        display_value(&stored),
        path.display()
    ))
}

/// Removes one setting from the chosen scope and reports the value that now takes effect along
/// with the layer it comes from.
fn reset(key: &str, scope: ConfigScope, global: &Path, cwd: &Path) -> Result<String> {
    let spec = resolve_key(key)?;
    reset_setting_in_scope(global, Some(cwd), scope, spec.key)?;
    let config = AppConfig::load_merged_from_file(global, Some(cwd))?;
    let effective = config.get_setting(spec.key)?;
    let global_table = read_table(global)?;
    let project_table = read_table(&project_file(global, cwd)?)?;
    Ok(format!(
        "{} = {} ({})",
        spec.key,
        display_value(&effective),
        source_of(spec, &global_table, &project_table)
    ))
}

/// Lists every setting. Text output is grouped by category; JSON is an array of objects with
/// `key`, `value`, `default`, `category`, `kind`, `source` and `description`.
fn list(json: bool, global: &Path, cwd: &Path) -> Result<String> {
    let config = AppConfig::load_merged_from_file(global, Some(cwd))?;
    let global_table = read_table(global)?;
    let project_table = read_table(&project_file(global, cwd)?)?;
    let rows = setting_specs()
        .iter()
        .map(|spec| {
            Ok(Row {
                spec,
                value: config.get_setting(spec.key)?,
                source: source_of(spec, &global_table, &project_table),
            })
        })
        .collect::<Result<Vec<_>>>()?;

    if json {
        let values: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "key": row.spec.key,
                    "value": row.value,
                    "default": row.spec.default_value(),
                    "category": row.spec.category.label(),
                    "kind": row.spec.kind.describe(),
                    "source": row.source,
                    "description": row.spec.description,
                })
            })
            .collect();
        return Ok(serde_json::to_string_pretty(&values)?);
    }

    let width = rows.iter().map(|r| r.spec.key.len()).max().unwrap_or(0);
    let mut lines = Vec::new();
    for category in SettingCategory::ALL {
        lines.push(format!("{}:", category.label()));
        for row in rows.iter().filter(|r| r.spec.category == category) {
            lines.push(format!(
                "  {:<width$} = {}  ({})",
                row.spec.key,
                display_value(&row.value),
                row.source
            ));
        }
        lines.push(String::new());
    }
    lines.pop();
    Ok(lines.join("\n"))
}

/// Checks the merged configuration and reports issues. Fails when any issue is an error.
fn validate(global: &Path, cwd: &Path) -> Result<String> {
    let config = AppConfig::load_merged_from_file(global, Some(cwd))?;
    let mut lines = Vec::new();
    let mut error_count = 0usize;
    for issue in config.validate() {
        let prefix = if issue.is_error() {
            error_count += 1;
            "ERROR"
        } else {
            "WARN"
        };
        lines.push(format!("[{prefix}] {}", issue.message));
    }
    if error_count > 0 {
        lines.push(format!(
            "Configuration has {error_count} validation error(s)"
        ));
        bail!("{}", lines.join("\n"));
    }
    lines.push(format!(
        "Configuration is valid ({} providers, permissions: {}, watch: {}s, auto-reload: {}).",
        config.providers.len(),
        config.effective_permissions().display_badge(),
        config.general.config_watch_interval_secs,
        config.general.auto_reload_config
    ));
    Ok(lines.join("\n"))
}

/// One row of `config list`: a registry entry with its effective value and source layer.
struct Row {
    spec: &'static SettingSpec,
    value: String,
    source: &'static str,
}

/// Resolves a full dotted key (`general.default_model`) or bare field name (`default_model`).
fn resolve_key(key: &str) -> Result<&'static SettingSpec> {
    find_setting(key).with_context(|| {
        format!("Unknown setting {key:?}; use `meh config list` to see valid keys")
    })
}

/// Maps the `--project` flag to a scope.
fn scope_from(project: bool) -> ConfigScope {
    if project {
        ConfigScope::Project
    } else {
        ConfigScope::Global
    }
}

/// Path of the project's `.meh/config.toml`.
fn project_file(global: &Path, cwd: &Path) -> Result<PathBuf> {
    Ok(scope_config_path(global, Some(cwd), ConfigScope::Project)?)
}

/// Which layer defines `spec` in the files on disk: `project`, `global`, or `default` when neither
/// file sets it.
fn source_of(spec: &SettingSpec, global: &toml::Table, project: &toml::Table) -> &'static str {
    if has_key(project, spec) {
        "project"
    } else if has_key(global, spec) {
        "global"
    } else {
        "default"
    }
}

fn has_key(table: &toml::Table, spec: &SettingSpec) -> bool {
    table
        .get(spec.category.section())
        .and_then(|section| section.get(spec.field()))
        .is_some()
}

/// Reads a TOML file as a table. A missing file is an empty table; no file is created.
fn read_table(path: &Path) -> Result<toml::Table> {
    match fs::read_to_string(path) {
        Ok(raw) => toml::from_str(&raw).with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Renders an empty optional value as `(unset)` for human-readable output.
fn display_value(value: &str) -> &str {
    if value.is_empty() {
        "(unset)"
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two providers plus a few global settings, used as the starting global file.
    const TWO_PROVIDERS: &str = "\
[general]
default_provider = \"alpha\"
default_model = \"alpha:m1\"
startup_usage_check = false

[sessions]
enable_cross_session_ipc = true

[[providers]]
id = \"alpha\"
display_name = \"Alpha\"
kind = \"codex_cli\"

[[providers]]
id = \"beta\"
display_name = \"Beta\"
kind = \"codex_cli\"
";

    /// A temp home and project. Keeps the `TempDir` alive for the duration of a test.
    struct Env {
        _dir: tempfile::TempDir,
        global: PathBuf,
        cwd: PathBuf,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("home/.meh/config.toml");
        let cwd = dir.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        Env {
            _dir: dir,
            global,
            cwd,
        }
    }

    fn write_global(env: &Env, raw: &str) {
        fs::create_dir_all(env.global.parent().unwrap()).unwrap();
        fs::write(&env.global, raw).unwrap();
    }

    fn project_path(env: &Env) -> PathBuf {
        env.cwd.join(".meh/config.toml")
    }

    fn table(path: &Path) -> toml::Table {
        toml::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn list_json(env: &Env) -> Vec<serde_json::Value> {
        let out = list(true, &env.global, &env.cwd).unwrap();
        serde_json::from_str(&out).unwrap()
    }

    fn json_row<'a>(rows: &'a [serde_json::Value], key: &str) -> &'a serde_json::Value {
        rows.iter().find(|r| r["key"] == key).unwrap()
    }

    fn set_cmd(env: &Env, key: &str, value: &str, project: bool) -> Result<String> {
        dispatch(
            &ConfigCommand::Set {
                key: key.into(),
                value: value.into(),
                project,
            },
            &env.global,
            &env.cwd,
        )
    }

    fn reset_cmd(env: &Env, key: &str, project: bool) -> Result<String> {
        dispatch(
            &ConfigCommand::Reset {
                key: key.into(),
                project,
            },
            &env.global,
            &env.cwd,
        )
    }

    #[test]
    fn project_set_writes_only_that_key_and_leaves_global_absent() {
        let env = env();
        let out = set_cmd(&env, "general.startup_usage_check", "false", true).unwrap();
        assert!(out.starts_with("general.startup_usage_check = false ("));
        let expected: toml::Table =
            toml::from_str("[general]\nstartup_usage_check = false\n").unwrap();
        assert_eq!(table(&project_path(&env)), expected);
        assert!(!env.global.exists(), "global config must not be created");
    }

    #[test]
    fn global_set_preserves_unrelated_keys_and_providers() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        set_cmd(&env, "sessions.heartbeat_interval_secs", "12", false).unwrap();

        let t = table(&env.global);
        assert_eq!(
            t["sessions"]["heartbeat_interval_secs"].as_integer(),
            Some(12)
        );
        assert_eq!(
            t["sessions"]["enable_cross_session_ipc"].as_bool(),
            Some(true)
        );
        assert_eq!(t["general"]["default_provider"].as_str(), Some("alpha"));
        assert_eq!(t["general"]["startup_usage_check"].as_bool(), Some(false));
        let providers = t["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[1]["id"].as_str(), Some("beta"));
        assert!(!project_path(&env).exists());
    }

    #[test]
    fn bare_key_resolves_and_prints_full_dotted_key() {
        let env = env();
        let out = set_cmd(&env, "heartbeat_interval_secs", "30", true).unwrap();
        assert!(
            out.starts_with("sessions.heartbeat_interval_secs = 30 ("),
            "{out}"
        );
        assert_eq!(
            dispatch(
                &ConfigCommand::Get {
                    key: "heartbeat_interval_secs".into()
                },
                &env.global,
                &env.cwd
            )
            .unwrap(),
            "30"
        );
    }

    #[test]
    fn get_unknown_key_is_an_error() {
        let env = env();
        let err = dispatch(
            &ConfigCommand::Get { key: "nope".into() },
            &env.global,
            &env.cwd,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Unknown setting"));
    }

    #[test]
    fn empty_optional_set_clears_the_key() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let out = set_cmd(&env, "general.default_model", "", false).unwrap();
        assert!(
            out.starts_with("general.default_model = (unset) ("),
            "{out}"
        );
        assert!(table(&env.global)["general"].get("default_model").is_none());
    }

    #[test]
    fn reset_removes_key_and_reports_effective_source() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let out = reset_cmd(&env, "general.startup_usage_check", false).unwrap();
        assert_eq!(out, "general.startup_usage_check = true (default)");
        assert!(table(&env.global)["general"]
            .get("startup_usage_check")
            .is_none());
    }

    #[test]
    fn reset_global_reports_remaining_project_override() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        set_cmd(&env, "general.startup_usage_check", "true", true).unwrap();
        let out = reset_cmd(&env, "startup_usage_check", false).unwrap();
        assert_eq!(out, "general.startup_usage_check = true (project)");
    }

    #[test]
    fn reset_project_drops_section_when_empty() {
        let env = env();
        set_cmd(&env, "sessions.heartbeat_interval_secs", "9", true).unwrap();
        reset_cmd(&env, "sessions.heartbeat_interval_secs", true).unwrap();
        assert!(table(&project_path(&env)).get("sessions").is_none());
    }

    #[test]
    fn list_json_reports_source_per_layer() {
        let env = env();
        write_global(&env, "[sessions]\nheartbeat_interval_secs = 12\n");
        set_cmd(&env, "general.startup_usage_check", "false", true).unwrap();
        let rows = list_json(&env);

        assert_eq!(rows.len(), setting_specs().len());
        let project = json_row(&rows, "general.startup_usage_check");
        assert_eq!(project["source"], "project");
        assert_eq!(project["value"], "false");
        assert_eq!(project["default"], "true");
        assert_eq!(project["kind"], "bool");

        let global = json_row(&rows, "sessions.heartbeat_interval_secs");
        assert_eq!(global["source"], "global");
        assert_eq!(global["value"], "12");
        assert_eq!(global["kind"], "integer 1..=300");

        let default = json_row(&rows, "keybindings.newline");
        assert_eq!(default["source"], "default");
        assert_eq!(
            default["kind"],
            "enum: alt+enter|shift+enter|ctrl+enter|ctrl+j"
        );
        assert_eq!(default["category"], "Keybindings");
        assert!(!default["description"].as_str().unwrap().is_empty());

        let optional = json_row(&rows, "general.default_model");
        assert_eq!(optional["kind"], "string?");
        assert_eq!(optional["value"], "");
    }

    #[test]
    fn list_text_groups_by_category_and_marks_source() {
        let env = env();
        set_cmd(&env, "general.startup_usage_check", "false", true).unwrap();
        let out = list(false, &env.global, &env.cwd).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let general = lines.iter().position(|l| *l == "General:").unwrap();
        let keybindings = lines.iter().position(|l| *l == "Keybindings:").unwrap();
        assert!(general < keybindings);
        assert!(lines.iter().any(
            |l| l.trim_start().starts_with("general.startup_usage_check")
                && l.contains("= false")
                && l.ends_with("(project)")
        ));
        assert!(lines
            .iter()
            .any(|l| l.contains("keybindings.newline") && l.ends_with("(default)")));
    }

    #[test]
    fn path_reports_both_scopes_with_existence() {
        let env = env();
        let out = path_report(&env.global, &env.cwd).unwrap();
        let expected_global = format!("global: {} (missing)", env.global.display());
        let expected_project = format!("project: {} (missing)", project_path(&env).display());
        assert_eq!(out, format!("{expected_global}\n{expected_project}"));
    }

    #[test]
    fn validate_passes_for_missing_files_without_creating_them() {
        let env = env();
        let out = dispatch(&ConfigCommand::Validate, &env.global, &env.cwd).unwrap();
        assert!(out.starts_with("Configuration is valid"), "{out}");
        assert!(!env.global.exists());
        assert!(!project_path(&env).exists());
    }

    #[test]
    fn validate_fails_on_invalid_permission_mode() {
        let env = env();
        write_global(&env, "[general]\ndefault_permission_mode = \"bogus\"\n");
        let err = dispatch(&ConfigCommand::Validate, &env.global, &env.cwd).unwrap_err();
        assert!(err.to_string().contains("validation error"), "{err}");
    }

    #[test]
    fn providers_enable_and_disable_toggle_the_flag() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let out = providers(
            &ProvidersCommand::Disable { id: "alpha".into() },
            &env.global,
            &env.cwd,
        )
        .unwrap();
        assert_eq!(out, "Provider alpha disabled.");
        assert_eq!(
            table(&env.global)["providers"][0]["enabled"].as_bool(),
            Some(false)
        );

        let out = providers(
            &ProvidersCommand::Enable { id: "alpha".into() },
            &env.global,
            &env.cwd,
        )
        .unwrap();
        assert_eq!(out, "Provider alpha enabled.");
        assert_eq!(
            table(&env.global)["providers"][0]["enabled"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn providers_set_updates_fields_and_empty_value_clears_them() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let out = providers(
            &ProvidersCommand::Set {
                id: "beta".into(),
                display_name: Some("Beta 2".into()),
                base_url: Some("https://example.com/v1".into()),
                default_model: Some("m2".into()),
            },
            &env.global,
            &env.cwd,
        )
        .unwrap();
        assert_eq!(out, "Provider beta updated.");
        let t = table(&env.global);
        assert_eq!(t["providers"][1]["display_name"].as_str(), Some("Beta 2"));
        assert_eq!(
            t["providers"][1]["base_url"].as_str(),
            Some("https://example.com/v1")
        );
        assert_eq!(t["providers"][1]["default_model"].as_str(), Some("m2"));

        providers(
            &ProvidersCommand::Set {
                id: "beta".into(),
                display_name: None,
                base_url: Some(String::new()),
                default_model: Some(String::new()),
            },
            &env.global,
            &env.cwd,
        )
        .unwrap();
        let t = table(&env.global);
        assert!(t["providers"][1].get("base_url").is_none());
        assert!(t["providers"][1].get("default_model").is_none());
        assert_eq!(t["providers"][1]["display_name"].as_str(), Some("Beta 2"));
    }

    #[test]
    fn providers_set_without_fields_is_rejected() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let before = fs::read(&env.global).unwrap();
        let err = providers(
            &ProvidersCommand::Set {
                id: "beta".into(),
                display_name: None,
                base_url: None,
                default_model: None,
            },
            &env.global,
            &env.cwd,
        )
        .unwrap_err();
        assert!(err.to_string().contains("at least one"));
        assert_eq!(fs::read(&env.global).unwrap(), before);
    }

    #[test]
    fn providers_set_rejects_invalid_base_url_and_leaves_file_untouched() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let before = fs::read(&env.global).unwrap();
        let result = providers(
            &ProvidersCommand::Set {
                id: "beta".into(),
                display_name: None,
                base_url: Some("ftp://example.com".into()),
                default_model: None,
            },
            &env.global,
            &env.cwd,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&env.global).unwrap(), before);
    }

    #[test]
    fn providers_remove_without_yes_is_refused() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let before = fs::read(&env.global).unwrap();
        let err = providers(
            &ProvidersCommand::Remove {
                id: "alpha".into(),
                yes: false,
            },
            &env.global,
            &env.cwd,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "Refusing to remove provider without --yes");
        assert_eq!(fs::read(&env.global).unwrap(), before);
    }

    #[test]
    fn providers_remove_with_yes_clears_references_to_it() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let out = providers(
            &ProvidersCommand::Remove {
                id: "alpha".into(),
                yes: true,
            },
            &env.global,
            &env.cwd,
        )
        .unwrap();
        assert_eq!(out, "Provider alpha removed.");
        let t = table(&env.global);
        let providers = t["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0]["id"].as_str(), Some("beta"));
        assert!(t["general"].get("default_provider").is_none());
        assert!(t["general"].get("default_model").is_none());
        assert_eq!(t["general"]["startup_usage_check"].as_bool(), Some(false));
    }

    #[test]
    fn providers_unknown_id_is_an_error() {
        let env = env();
        write_global(&env, TWO_PROVIDERS);
        let err = providers(
            &ProvidersCommand::Enable { id: "zeta".into() },
            &env.global,
            &env.cwd,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Unknown provider: zeta"));
    }
}
