use crate::mcp::{validate_server_for_save, ServerConfig};
use anyhow::{Context, Result};
use std::path::Path;
pub fn build_preset_server_config(
    preset_id: &str,
    workspace_root: &Path,
    custom_url: Option<&str>,
) -> Result<ServerConfig> {
    let entry = meh_core::mcp_connector(preset_id).context("unknown MCP preset")?;
    if let Some(url) = custom_url {
        anyhow::ensure!(
            entry.supports_custom_url,
            "preset does not support a custom URL"
        );
        let config = ServerConfig::Http { url: url.into() };
        validate_server_for_save(&config)?;
        return Ok(config);
    }
    let root = workspace_root
        .canonicalize()
        .context("invalid workspace root")?;
    anyhow::ensure!(root.is_dir(), "workspace root must be a directory");
    let root = root.to_str().context("workspace root is not valid UTF-8")?;
    Ok(ServerConfig::Stdio {
        command: entry.command.into(),
        args: entry
            .args
            .iter()
            .map(|a| a.replace(meh_core::WORKSPACE_ROOT_PLACEHOLDER, root))
            .collect(),
        env: Default::default(),
    })
}
pub fn server_config_preview(config: &ServerConfig) -> String {
    match config {
        ServerConfig::Stdio { command, args, .. } => std::iter::once(command.as_str())
            .chain(args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        ServerConfig::Http { url } | ServerConfig::HttpWithHeaders { url, .. } => {
            match reqwest::Url::parse(url) {
                Ok(mut url) => {
                    let _ = url.set_username("");
                    let _ = url.set_password(None);
                    url.set_query(None);
                    url.set_fragment(None);
                    format!("http {url}")
                }
                Err(_) => "http <invalid URL>".into(),
            }
        }
    }
}
pub fn preset_install_command(preset_id: &str) -> Option<Vec<String>> {
    Some(
        meh_core::mcp_connector(preset_id)?
            .optional_install_cmd?
            .iter()
            .map(|s| (*s).into())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presets_have_no_secrets_and_use_workspace() {
        let dir = tempfile::tempdir().unwrap();
        for preset in meh_core::MCP_CONNECTOR_CATALOG {
            let config = build_preset_server_config(preset.id, dir.path(), None).unwrap();
            if let ServerConfig::Stdio { args, env, .. } = config {
                assert!(env.is_empty());
                if preset.id == "filesystem" {
                    assert_eq!(
                        args.last().unwrap(),
                        &dir.path().canonicalize().unwrap().to_string_lossy()
                    );
                }
            } else {
                panic!("expected stdio");
            }
            assert_eq!(
                build_preset_server_config(preset.id, dir.path(), Some("https://example.com"))
                    .is_ok(),
                preset.supports_custom_url
            );
        }
    }
}
