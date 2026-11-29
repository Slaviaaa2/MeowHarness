use crate::settings::{read_table, write_table};
use meh_core::{MehError, RemoteAccessMode, RemoteHostConfig, Result};
use std::path::Path;

fn array<'a>(table: &'a mut toml::Table, key: &str) -> Result<&'a mut Vec<toml::Value>> {
    table
        .entry(key)
        .or_insert_with(|| toml::Value::Array(vec![]))
        .as_array_mut()
        .ok_or_else(|| MehError::Config(format!("{key} must be an array")))
}
pub fn upsert_remote_in_file(path: &Path, remote: &RemoteHostConfig) -> Result<()> {
    remote
        .validate()
        .map_err(|e| MehError::Config(e.to_string()))?;
    let mut table = read_table(path)?.unwrap_or_default();
    let entries = array(&mut table, "remotes")?;
    let value = toml::Value::try_from(remote)
        .map_err(|_| MehError::Config("could not serialize remote".into()))?;
    if let Some(entry) = entries
        .iter_mut()
        .find(|e| e.get("id").and_then(toml::Value::as_str) == Some(&remote.id))
    {
        *entry = value;
    } else {
        entries.push(value);
    }
    write_table(path, &table)
}
pub fn remove_remote_in_file(path: &Path, id: &str) -> Result<bool> {
    let Some(mut table) = read_table(path)? else {
        return Ok(false);
    };
    let Some(value) = table.get_mut("remotes") else {
        return Ok(false);
    };
    let entries = value
        .as_array_mut()
        .ok_or_else(|| MehError::Config("remotes must be an array".into()))?;
    let len = entries.len();
    entries.retain(|e| e.get("id").and_then(toml::Value::as_str) != Some(id));
    if len == entries.len() {
        return Ok(false);
    }
    if entries.is_empty() {
        table.remove("remotes");
    }
    write_table(path, &table)?;
    Ok(true)
}
fn change(path: &Path, id: &str, key: &str, value: toml::Value) -> Result<()> {
    let mut table = read_table(path)?.unwrap_or_default();
    let entries = array(&mut table, "remotes")?;
    let entry = entries
        .iter_mut()
        .find(|e| e.get("id").and_then(toml::Value::as_str) == Some(id))
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| MehError::Config("remote not found".into()))?;
    entry.insert(key.into(), value);
    write_table(path, &table)
}
pub fn set_remote_access_mode_in_file(path: &Path, id: &str, mode: RemoteAccessMode) -> Result<()> {
    change(
        path,
        id,
        "access_mode",
        toml::Value::try_from(mode).map_err(|_| MehError::Config("invalid mode".into()))?,
    )
}
pub fn set_remote_enabled_in_file(path: &Path, id: &str, enabled: bool) -> Result<()> {
    change(path, id, "enabled", toml::Value::Boolean(enabled))
}
pub fn add_acp_agent_in_file(
    path: &Path,
    id: &str,
    display_name: &str,
    command: &str,
    args: &[String],
) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(MehError::Config("invalid provider id".into()));
    }
    if command.trim().is_empty()
        || command.chars().any(char::is_control)
        || args.iter().any(|a| a.chars().any(char::is_control))
    {
        return Err(MehError::Config("invalid command".into()));
    }
    let mut table = read_table(path)?.unwrap_or_default();
    let entries = array(&mut table, "providers")?;
    if entries
        .iter()
        .any(|e| e.get("id").and_then(toml::Value::as_str) == Some(id))
    {
        return Err(MehError::Config("duplicate provider id".into()));
    }
    let mut entry = toml::Table::new();
    entry.insert("id".into(), id.into());
    entry.insert("display_name".into(), display_name.into());
    entry.insert("kind".into(), "acp_agent".into());
    entry.insert("command".into(), command.into());
    entry.insert(
        "args".into(),
        toml::Value::Array(args.iter().cloned().map(toml::Value::String).collect()),
    );
    entry.insert("enabled".into(), true.into());
    entries.push(entry.into());
    write_table(path, &table)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_crud_and_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general]\nstartup_usage_check = false\n").unwrap();
        let remote = RemoteHostConfig::new("host", "user", "example.com");
        upsert_remote_in_file(&path, &remote).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut invalid = remote.clone();
        invalid.host = "-bad".into();
        assert!(upsert_remote_in_file(&path, &invalid).is_err());
        assert_eq!(before, std::fs::read(&path).unwrap());
        set_remote_access_mode_in_file(&path, "host", RemoteAccessMode::Allow).unwrap();
        set_remote_enabled_in_file(&path, "host", false).unwrap();
        let config: crate::AppConfig =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config.remotes[0].access_mode, RemoteAccessMode::Allow);
        assert!(!config.remotes[0].enabled);
        assert!(!config.general.startup_usage_check);
        assert!(remove_remote_in_file(&path, "host").unwrap());
        assert!(!remove_remote_in_file(&path, "host").unwrap());
    }
    #[test]
    fn validate_reports_duplicate_and_invalid_remotes() {
        let mut config = crate::AppConfig {
            remotes: vec![
                RemoteHostConfig::new("dup", "user", "example.com"),
                RemoteHostConfig::new("dup", "user", "example.org"),
                RemoteHostConfig::new("bad", "user", "-oProxyCommand=x"),
            ],
            ..Default::default()
        };
        config.remotes[0].port = 0;
        let issues = format!("{:?}", config.validate());
        assert!(issues.contains("remotes[1]: duplicate id"), "{issues}");
        assert!(
            issues.contains("remotes[0]: invalid remote port"),
            "{issues}"
        );
        assert!(
            issues.contains("remotes[2]: invalid remote host"),
            "{issues}"
        );
    }

    #[test]
    fn acp_agent_is_appended_once_and_preserves_other_providers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[[providers]]\nid = \"alpha\"\ndisplay_name = \"Alpha\"\nkind = \"openai_compatible\"\n",
        )
        .unwrap();
        add_acp_agent_in_file(&path, "t3", "T3", "t3-acp", &["--stdio".into()]).unwrap();
        assert!(add_acp_agent_in_file(&path, "t3", "T3", "t3-acp", &[]).is_err());
        assert!(add_acp_agent_in_file(&path, "-x", "X", "cmd", &[]).is_err());
        assert!(add_acp_agent_in_file(&path, "y", "Y", " ", &[]).is_err());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("alpha") && raw.contains("acp_agent") && raw.contains("--stdio"));
    }

    #[test]
    fn project_cannot_grant_allow() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let path = project.join(".meh/config.toml");
        let mut remote = RemoteHostConfig::new("host", "user", "example.com");
        remote.access_mode = RemoteAccessMode::Allow;
        upsert_remote_in_file(&path, &remote).unwrap();
        let config =
            crate::AppConfig::load_merged_from_file(&dir.path().join("missing"), Some(&project))
                .unwrap();
        assert_eq!(config.remotes[0].access_mode, RemoteAccessMode::Ask);
    }
}
