//! Registering Meow Harness in other apps (see [`meh_core::App`]): ACP clients start
//! `meh --acp`, OpenCode starts `meh mcp serve`, and terminal hosts such as Orca start `meh`.
//!
//! Only the entry Meow Harness owns is written; every other setting is preserved, an
//! existing file is backed up to `<file>.bak`, and files that are not plain JSON are refused.
use meh_core::App;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// Whether `app`'s settings file registers Meow Harness, and with which command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStatus {
    pub app: App,
    /// `None` for apps that are set up in their own UI.
    pub settings_path: Option<PathBuf>,
    pub configured_command: Option<String>,
}

/// Result of writing the Meow Harness entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupOutcome {
    pub settings_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    /// An entry already existed and was replaced.
    pub updated: bool,
}

/// The `meh` binary other apps should launch. Prefers an installed `~/.local/bin/meh` over
/// a transient `target/{debug,release}` build.
pub fn preferred_meh_binary() -> PathBuf {
    let current = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_else(|_| PathBuf::from("meh"));
    let current_str = current.to_string_lossy();
    let build_artifact = [
        "/target/debug/",
        "/target/release/",
        "\\target\\debug\\",
        "\\target\\release\\",
    ]
    .iter()
    .any(|dir| current_str.contains(dir));
    if build_artifact {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let installed = home.join(".local").join("bin").join("meh");
            if installed.is_file() {
                return installed;
            }
        }
    }
    current
}

/// Top-level key and entry name Meow Harness owns in `app`'s settings file.
fn slot(app: App) -> Option<(&'static str, &'static str)> {
    match app {
        App::T3Code => Some(("providerInstances", "meh")),
        App::Zed | App::JetBrains => Some(("agent_servers", "Meow Harness")),
        App::OpenCode => Some(("mcp", "meow-harness")),
        App::Orca | App::OtherAcp => None,
    }
}

fn entry(app: App, binary: &Path) -> Value {
    let command = binary.to_string_lossy();
    let args = app.link().args();
    match app {
        App::T3Code => json!({
            "driver": "acpRegistry",
            "displayName": "Meow Harness",
            "enabled": true,
            "usageAccess": "allowed",
            "config": { "source": "local", "commandPath": command, "commandArgs": args }
        }),
        App::OpenCode => {
            let mut argv = vec![command.into_owned()];
            argv.extend(args.iter().map(|a| a.to_string()));
            json!({ "type": "local", "command": argv, "enabled": true })
        }
        App::Zed | App::JetBrains | App::OtherAcp | App::Orca => {
            json!({ "command": command, "args": args, "env": {} })
        }
    }
}

/// Command of a registered entry, in any of the shapes written by [`entry`].
fn entry_command(entry: &Value) -> Option<String> {
    let command = entry
        .pointer("/config/commandPath")
        .or_else(|| entry.get("command"))?;
    command
        .as_str()
        .or_else(|| command.as_array()?.first()?.as_str())
        .map(ToOwned::to_owned)
}

/// What to paste or type into `app`: its settings fragment, or the values for its UI.
pub fn snippet(app: App, binary: &Path) -> String {
    match (app, slot(app)) {
        (_, Some((key, name))) => {
            let mut fragment = json!({ key: { name: entry(app, binary) } });
            if app == App::OpenCode {
                fragment["$schema"] = json!("https://opencode.ai/config.json");
            }
            serde_json::to_string_pretty(&fragment).expect("JSON value serializes")
        }
        (App::Orca, None) => format!(
            "Name:      Meow Harness\nCommand:   {}\nArguments: (none)",
            binary.display()
        ),
        (_, None) => {
            serde_json::to_string_pretty(&entry(app, binary)).expect("JSON value serializes")
        }
    }
}

/// Inspect `app`'s settings file (or `path` instead, when given).
pub fn inspect(app: App, path: Option<&Path>) -> AppStatus {
    let settings_path = path.map(Path::to_path_buf).or_else(|| app.settings_path());
    let configured_command = match (slot(app), settings_path.as_deref()) {
        (Some((key, name)), Some(path)) => std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|root| root.get(key)?.get(name).and_then(entry_command)),
        _ => None,
    };
    AppStatus {
        app,
        settings_path,
        configured_command,
    }
}

fn settings_target(
    app: App,
    path: Option<&Path>,
) -> anyhow::Result<(&'static str, &'static str, PathBuf)> {
    let (key, name) = slot(app).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is set up in its own settings: {}",
            app.display_name(),
            app.manual_steps().unwrap_or_default()
        )
    })?;
    let path = path
        .map(Path::to_path_buf)
        .or_else(|| app.settings_path())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "cannot locate the {} settings file; pass a path",
                app.display_name()
            )
        })?;
    Ok((key, name, path))
}

/// Register Meow Harness in `app`'s settings file (or `path`), launching `binary`.
pub fn install(app: App, path: Option<&Path>, binary: &Path) -> anyhow::Result<SetupOutcome> {
    let (key, name, path) = settings_target(app, path)?;
    let mut root = read_json_object_or_empty(&path)?;
    if app == App::OpenCode && !path.exists() {
        root.insert("$schema".into(), json!("https://opencode.ai/config.json"));
    }
    let section = root
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: `{key}` is not a JSON object", path.display()))?;
    let updated = section.insert(name.into(), entry(app, binary)).is_some();
    let backup_path = backup_and_write_json_atomic(&path, &root)?;
    Ok(SetupOutcome {
        settings_path: path,
        backup_path,
        updated,
    })
}

/// Remove only the Meow Harness entry. `Ok(false)` when there was none.
pub fn remove(app: App, path: Option<&Path>) -> anyhow::Result<bool> {
    let (key, name, path) = settings_target(app, path)?;
    if !path.is_file() {
        return Ok(false);
    }
    let mut root = read_json_object_or_empty(&path)?;
    let removed = root
        .get_mut(key)
        .and_then(Value::as_object_mut)
        .and_then(|section| section.remove(name))
        .is_some();
    if removed {
        backup_and_write_json_atomic(&path, &root)?;
    }
    Ok(removed)
}

fn read_json_object_or_empty(path: &Path) -> anyhow::Result<Map<String, Value>> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let value: Value = serde_json::from_str(&raw).map_err(|err| {
        anyhow::anyhow!(
            "{} is not plain JSON (refusing to overwrite; comments are not supported): {err}",
            path.display()
        )
    })?;
    match value {
        Value::Object(map) => Ok(map),
        _ => anyhow::bail!(
            "{} must contain a top-level JSON object (refusing to overwrite)",
            path.display()
        ),
    }
}

fn backup_and_write_json_atomic(
    path: &Path,
    root: &Map<String, Value>,
) -> anyhow::Result<Option<PathBuf>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let backup_path = if path.is_file() {
        let mut bak = path.as_os_str().to_os_string();
        bak.push(".bak");
        let bak = PathBuf::from(bak);
        std::fs::copy(path, &bak)?;
        Some(bak)
    } else {
        None
    };
    let serialized = format!("{}\n", serde_json::to_string_pretty(root)?);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let tmp = parent.join(format!(".{file_name}.meh-tmp-{}", std::process::id()));
    std::fs::write(&tmp, serialized)?;
    std::fs::rename(&tmp, path)?;
    Ok(backup_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn snippets_use_each_apps_own_integration() {
        let bin = Path::new("/tmp/a\"b");
        let t3: Value = serde_json::from_str(&snippet(App::T3Code, bin)).unwrap();
        assert_eq!(t3["providerInstances"]["meh"]["driver"], "acpRegistry");
        assert_eq!(
            t3["providerInstances"]["meh"]["config"]["commandPath"],
            "/tmp/a\"b"
        );
        assert_eq!(
            t3["providerInstances"]["meh"]["config"]["commandArgs"][0],
            "--acp"
        );
        for app in [App::Zed, App::JetBrains] {
            let value: Value = serde_json::from_str(&snippet(app, bin)).unwrap();
            assert_eq!(value["agent_servers"]["Meow Harness"]["args"][0], "--acp");
        }
        let generic: Value = serde_json::from_str(&snippet(App::OtherAcp, bin)).unwrap();
        assert_eq!(generic["command"], "/tmp/a\"b");
        assert_eq!(generic["args"][0], "--acp");
        let opencode: Value = serde_json::from_str(&snippet(App::OpenCode, bin)).unwrap();
        assert_eq!(
            opencode["mcp"]["meow-harness"]["command"],
            json!(["/tmp/a\"b", "mcp", "serve"])
        );
        let orca = snippet(App::Orca, bin);
        assert!(
            orca.contains("Command:   /tmp/a\"b") && orca.contains("(none)"),
            "{orca}"
        );
    }

    #[test]
    fn manual_apps_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.json");
        let error = install(App::Orca, Some(&path), Path::new("/bin/meh")).unwrap_err();
        assert!(error.to_string().contains("Settings → Agents"), "{error}");
        assert!(remove(App::OtherAcp, Some(&path)).is_err());
        assert!(!path.exists());
        assert_eq!(inspect(App::Orca, None).configured_command, None);
    }

    #[test]
    fn opencode_mcp_install_update_remove_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/meh/bin/meh");

        // Missing file: created with `$schema` and the meow-harness MCP entry.
        let fresh = dir.path().join("nested").join("opencode.json");
        let outcome = install(App::OpenCode, Some(&fresh), bin).unwrap();
        assert!(!outcome.updated);
        let root = read(&fresh);
        assert_eq!(root["$schema"], "https://opencode.ai/config.json");
        assert_eq!(
            root["mcp"]["meow-harness"],
            json!({"type":"local","command":["/opt/meh/bin/meh","mcp","serve"],"enabled":true})
        );
        assert_eq!(
            inspect(App::OpenCode, Some(&fresh))
                .configured_command
                .as_deref(),
            Some("/opt/meh/bin/meh")
        );

        // Existing file: unrelated keys and MCP servers survive; a backup is written.
        let existing = dir.path().join("opencode.json");
        let original = json!({
            "$schema": "https://opencode.ai/config.json",
            "theme": "sakura",
            "mcp": {"unityMCP": {"type":"remote","url":"http://127.0.0.1:8080/mcp","enabled":true}}
        });
        std::fs::write(&existing, serde_json::to_string_pretty(&original).unwrap()).unwrap();
        assert_eq!(
            inspect(App::OpenCode, Some(&existing)).configured_command,
            None
        );
        let outcome = install(App::OpenCode, Some(&existing), bin).unwrap();
        assert!(outcome.backup_path.as_ref().is_some_and(|p| p.exists()));
        assert!(
            install(App::OpenCode, Some(&existing), bin)
                .unwrap()
                .updated
        );
        let root = read(&existing);
        assert_eq!(root["theme"], "sakura");
        assert_eq!(root["mcp"]["unityMCP"], original["mcp"]["unityMCP"]);

        assert!(remove(App::OpenCode, Some(&existing)).unwrap());
        let root = read(&existing);
        assert!(root["mcp"].get("meow-harness").is_none());
        assert_eq!(root["mcp"]["unityMCP"], original["mcp"]["unityMCP"]);
        assert!(!remove(App::OpenCode, Some(&existing)).unwrap());

        // JSONC / invalid JSON is refused and left untouched.
        let jsonc = dir.path().join("jsonc.json");
        let raw = "{\n  // comment\n  \"mcp\": {}\n}\n";
        std::fs::write(&jsonc, raw).unwrap();
        assert!(install(App::OpenCode, Some(&jsonc), bin).is_err());
        assert_eq!(std::fs::read_to_string(&jsonc).unwrap(), raw);
    }

    #[test]
    fn acp_app_install_update_and_remove_preserves_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let t3 = dir.path().join("t3-settings.json");
        std::fs::write(
            &t3,
            serde_json::to_string_pretty(&json!({
                "theme": "dark",
                "providerInstances": { "codex": { "driver": "codex", "enabled": true } }
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(inspect(App::T3Code, Some(&t3)).configured_command, None);

        let bin = Path::new("/home/user/.local/bin/meh");
        let outcome = install(App::T3Code, Some(&t3), bin).unwrap();
        assert!(!outcome.updated);
        assert!(outcome.backup_path.as_ref().is_some_and(|p| p.is_file()));
        assert_eq!(
            inspect(App::T3Code, Some(&t3))
                .configured_command
                .as_deref(),
            Some("/home/user/.local/bin/meh")
        );
        let raw = read(&t3);
        assert_eq!(raw["theme"], "dark");
        assert_eq!(raw["providerInstances"]["codex"]["driver"], "codex");
        assert_eq!(raw["providerInstances"]["meh"]["config"]["source"], "local");
        assert!(install(App::T3Code, Some(&t3), bin).unwrap().updated);

        assert!(remove(App::T3Code, Some(&t3)).unwrap());
        let cleaned = read(&t3);
        assert_eq!(cleaned["theme"], "dark");
        assert_eq!(cleaned["providerInstances"]["codex"]["driver"], "codex");
        assert!(cleaned["providerInstances"].get("meh").is_none());
        assert!(!remove(App::T3Code, Some(&t3)).unwrap());

        // A brand-new settings file gets its parent directories and no backup.
        for (app, file) in [
            (App::Zed, "zed/settings.json"),
            (App::JetBrains, ".jetbrains/acp.json"),
        ] {
            let path = dir.path().join(file);
            let outcome = install(app, Some(&path), bin).unwrap();
            assert!(!outcome.updated && outcome.backup_path.is_none());
            assert_eq!(
                inspect(app, Some(&path)).configured_command.as_deref(),
                Some("/home/user/.local/bin/meh")
            );
            assert_eq!(
                read(&path)["agent_servers"]["Meow Harness"]["args"],
                json!(["--acp"])
            );
        }
    }
}
