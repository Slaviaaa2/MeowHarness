//! `meh login opencode`: registers the locally installed OpenCode CLI as a provider.
//!
//! No credentials are handled here. OpenCode keeps its own model-provider logins, so
//! meh only records the binary (when it is not on `PATH`) and a `CliSession` auth method.
use anyhow::{anyhow, bail, Context, Result};
use meh_config::AppConfig;
use meh_core::{AuthMethod, ProviderConfig, ProviderKind};
use std::{
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PROVIDER_ID: &str = "opencode";
const DISPLAY_NAME: &str = "OpenCode";
const NOT_FOUND: &str =
    "OpenCode CLI not found. Install it with: curl -fsSL https://opencode.ai/install | bash";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Accepted `meh login <kind>` spellings that select this flow.
pub(crate) fn is_opencode_kind(kind: &str) -> bool {
    matches!(kind, "opencode" | "open_code" | "opencode_cli" | "oc")
}

/// An OpenCode binary that was located on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenCodeBinary {
    pub path: PathBuf,
    /// `true` when the binary sits in a `PATH` directory, so meh can call it by name.
    pub on_path: bool,
}

/// Registers the OpenCode CLI in `config_path` and returns the summary to print.
///
/// `resolve` locates the binary, and `probe_version` runs it to read its version. Both are
/// injected so the flow can be tested without a real installation.
pub(crate) fn login_opencode_at(
    config_path: &Path,
    resolve: impl Fn() -> Option<OpenCodeBinary>,
    probe_version: impl Fn(&Path) -> Result<String>,
) -> Result<String> {
    let Some(binary) = resolve() else {
        bail!(NOT_FOUND);
    };
    let version = probe_version(&binary.path)?;
    let mut config = AppConfig::load_from_path(config_path)?;
    if let Some(existing) = config
        .providers
        .iter()
        .find(|p| p.kind == ProviderKind::OpenCodeCli)
    {
        return Ok(format!(
            "OpenCode {version} found at {}\nProvider '{}' (OpenCode CLI) is already registered; nothing changed.",
            binary.path.display(),
            existing.id
        ));
    }
    let id = next_free_id(&config);
    let default_model = meh_core::default_models_for_kind(ProviderKind::OpenCodeCli)
        .first()
        .map(|model| model.id.clone());
    config.providers.push(ProviderConfig {
        id: id.clone(),
        display_name: DISPLAY_NAME.into(),
        kind: ProviderKind::OpenCodeCli,
        enabled: true,
        base_url: None,
        default_model,
        command: (!binary.on_path).then(|| binary.path.to_string_lossy().into_owned()),
        args: vec![],
        auth_method: AuthMethod::CliSession,
        reset_ticket_supported: false,
    });
    if config.general.default_provider.is_none() {
        config.general.default_provider = Some(id.clone());
    }
    config.save_to_path(config_path)?;
    Ok(format!(
        "OpenCode {version} found at {}\nRegistered provider '{id}' (OpenCode CLI).\nNext: run 'opencode auth login' to add model-provider credentials, then pick a model with /model in meh.",
        binary.path.display()
    ))
}

/// `opencode`, or the first free `opencode-N` when that ID is taken by another provider.
fn next_free_id(config: &AppConfig) -> String {
    let free = |id: &str| !config.providers.iter().any(|p| p.id == id);
    if free(PROVIDER_ID) {
        return PROVIDER_ID.into();
    }
    (2u32..)
        .map(|n| format!("{PROVIDER_ID}-{n}"))
        .find(|id| free(id))
        .expect("an unbounded ID search always finds a free ID")
}

/// Finds the binary the same way the provider adapter will: `PATH` first, then
/// `~/.opencode/bin/opencode`. The bare `opencode` fallback counts as not found.
pub(crate) fn locate_opencode(
    path_env: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<OpenCodeBinary> {
    let found = meh_providers::opencode::resolve_opencode_binary(None, path_env, home);
    if found == Path::new("opencode") {
        return None;
    }
    let on_path = path_env.is_some_and(|path| {
        std::env::split_paths(path).any(|dir| found.parent() == Some(dir.as_path()))
    });
    Some(OpenCodeBinary {
        path: found,
        on_path,
    })
}

/// Pulls the version out of `opencode --version` output, e.g. `1.4.2` or `opencode 1.4.2`.
pub(crate) fn parse_version(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| line.split_whitespace().last())
        .map(str::to_owned)
}

fn real_probe(binary: &Path) -> Result<String> {
    let mut child = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to run {}", binary.display()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("missing stdout from {}", binary.display()))?;
    let reader = std::thread::spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        output
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= PROBE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            bail!("`opencode --version` timed out");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let output = reader.join().unwrap_or_default();
    if !status.success() {
        bail!("`opencode --version` exited with {status}");
    }
    parse_version(&output).ok_or_else(|| anyhow!("`opencode --version` printed no version"))
}

/// Entry point for `meh login opencode`, using the real environment.
pub(crate) fn run_login_opencode(config_path: &Path) -> Result<String> {
    let path_env = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    login_opencode_at(
        config_path,
        || locate_opencode(path_env.as_deref(), home.as_deref()),
        real_probe,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const VERSION_OUTPUT: &str = "1.4.2\n";

    fn fake_binary(path: &str, on_path: bool) -> impl Fn() -> Option<OpenCodeBinary> + '_ {
        move || {
            Some(OpenCodeBinary {
                path: PathBuf::from(path),
                on_path,
            })
        }
    }

    fn fake_probe(output: &'static str) -> impl Fn(&Path) -> Result<String> {
        move |_| parse_version(output).ok_or_else(|| anyhow!("no version"))
    }

    fn config_providers(path: &Path) -> Vec<ProviderConfig> {
        AppConfig::load_from_path(path).unwrap().providers
    }

    #[test]
    fn registers_opencode_from_path_without_command() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let summary = login_opencode_at(
            &path,
            fake_binary("/usr/bin/opencode", true),
            fake_probe(VERSION_OUTPUT),
        )
        .unwrap();
        assert!(
            summary.contains("OpenCode 1.4.2 found at /usr/bin/opencode"),
            "{summary}"
        );
        assert!(
            summary.contains("Registered provider 'opencode' (OpenCode CLI)."),
            "{summary}"
        );
        assert!(
            summary.contains("Next: run 'opencode auth login'"),
            "{summary}"
        );
        let providers = config_providers(&path);
        assert_eq!(providers.len(), 1);
        let provider = &providers[0];
        assert_eq!(provider.id, "opencode");
        assert_eq!(provider.display_name, "OpenCode");
        assert_eq!(provider.kind, ProviderKind::OpenCodeCli);
        assert!(provider.enabled);
        assert_eq!(provider.base_url, None);
        assert_eq!(provider.command, None);
        assert!(provider.args.is_empty());
        assert_eq!(provider.auth_method, AuthMethod::CliSession);
        assert!(!provider.reset_ticket_supported);
        assert_eq!(
            provider.default_model.as_deref(),
            meh_core::default_models_for_kind(ProviderKind::OpenCodeCli)
                .first()
                .map(|m| m.id.as_str())
        );
        assert_eq!(
            AppConfig::load_from_path(&path)
                .unwrap()
                .general
                .default_provider
                .as_deref(),
            Some("opencode")
        );
    }

    #[test]
    fn stores_command_only_for_non_path_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let fallback = "/home/user/.opencode/bin/opencode";
        login_opencode_at(
            &path,
            fake_binary(fallback, false),
            fake_probe(VERSION_OUTPUT),
        )
        .unwrap();
        let providers = config_providers(&path);
        assert_eq!(providers[0].command.as_deref(), Some(fallback));
    }

    #[test]
    fn second_registration_does_not_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        login_opencode_at(
            &path,
            fake_binary("/usr/bin/opencode", true),
            fake_probe(VERSION_OUTPUT),
        )
        .unwrap();
        let summary = login_opencode_at(
            &path,
            fake_binary("/usr/bin/opencode", true),
            fake_probe(VERSION_OUTPUT),
        )
        .unwrap();
        assert!(summary.contains("already registered"), "{summary}");
        assert!(!summary.contains("Registered provider"), "{summary}");
        let providers = config_providers(&path);
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "opencode");
    }

    #[test]
    fn taken_id_gets_numbered_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut config = AppConfig::default();
        config.providers.push(ProviderConfig {
            id: "opencode".into(),
            display_name: "Other".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: Some("http://127.0.0.1:9/v1".into()),
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        });
        config.save_to_path(&path).unwrap();
        let summary = login_opencode_at(
            &path,
            fake_binary("/usr/bin/opencode", true),
            fake_probe(VERSION_OUTPUT),
        )
        .unwrap();
        assert!(
            summary.contains("Registered provider 'opencode-2'"),
            "{summary}"
        );
        let ids: Vec<String> = config_providers(&path).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["opencode".to_string(), "opencode-2".to_string()]);
    }

    #[test]
    fn missing_binary_reports_install_hint_and_leaves_config_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let probed = Cell::new(false);
        let error = login_opencode_at(
            &path,
            || None,
            |_| {
                probed.set(true);
                Ok(String::new())
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), NOT_FOUND);
        assert!(error
            .to_string()
            .contains("curl -fsSL https://opencode.ai/install | bash"));
        assert!(!probed.get());
        assert!(!path.exists());
    }

    #[test]
    fn probe_failure_leaves_config_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let error = login_opencode_at(&path, fake_binary("/usr/bin/opencode", true), |_| {
            Err(anyhow!("`opencode --version` timed out"))
        })
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(!path.exists());
    }

    #[test]
    fn parse_version_takes_last_token_of_first_line() {
        assert_eq!(parse_version("1.4.2\n").as_deref(), Some("1.4.2"));
        assert_eq!(
            parse_version("\n  opencode 1.4.2  \n").as_deref(),
            Some("1.4.2")
        );
        assert_eq!(parse_version("  \n\n"), None);
    }

    #[test]
    fn locate_prefers_path_and_marks_fallback_as_not_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let path_dir = dir.path().join("path-bin");
        let home = dir.path().join("home");
        let fallback_dir = home.join(".opencode/bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&fallback_dir).unwrap();
        let fallback = fallback_dir.join("opencode");
        std::fs::write(&fallback, "").unwrap();
        let path_env = std::env::join_paths([&path_dir]).unwrap();

        assert_eq!(
            locate_opencode(Some(path_env.as_os_str()), Some(&home)),
            Some(OpenCodeBinary {
                path: fallback.clone(),
                on_path: false,
            })
        );

        let on_path = path_dir.join("opencode");
        std::fs::write(&on_path, "").unwrap();
        assert_eq!(
            locate_opencode(Some(path_env.as_os_str()), Some(&home)),
            Some(OpenCodeBinary {
                path: on_path,
                on_path: true,
            })
        );
    }

    #[test]
    fn locate_returns_none_when_nothing_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let path_env = std::env::join_paths([&empty]).unwrap();
        assert_eq!(
            locate_opencode(Some(path_env.as_os_str()), Some(dir.path())),
            None
        );
        assert_eq!(locate_opencode(None, None), None);
    }

    #[test]
    fn login_kind_aliases_are_recognized() {
        for kind in ["opencode", "open_code", "opencode_cli", "oc"] {
            assert!(is_opencode_kind(kind), "{kind}");
        }
        assert!(!is_opencode_kind("chatgpt"));
    }
}
