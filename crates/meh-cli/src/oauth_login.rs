//! Interactive, loopback-only ChatGPT OAuth onboarding.
use anyhow::{bail, Context, Result};
use meh_config::{
    credentials::{CredentialStore, KeyringCredentialStore},
    AppConfig,
};
use meh_core::{AuthMethod, ProviderConfig, ProviderKind};
use meh_providers::chatgpt_oauth::{
    load_or_create_host_id, AuthorizationAttempt, LoopbackListener,
};
use std::{
    io::{self, Write},
    path::Path,
    time::Duration,
};

const PROVIDER_ID: &str = "chatgpt";

/// Best-effort launch of the user's system browser for a local loopback OAuth login URL.
/// Returns `true` if a launcher process was spawned.
pub fn try_open_browser(url: &str) -> bool {
    if !url.starts_with("http://127.0.0.1:") {
        return false;
    }
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

/// The URL is shown locally to the user; callback codes and tokens are never printed.
pub fn login() -> Result<()> {
    login_with(|url, opened| {
        if opened {
            println!(
                "Opened your browser to sign in with ChatGPT.\nIf it did not open, visit:\n{url}"
            );
        } else {
            println!("Open this link in your browser to sign in with ChatGPT:\n{url}");
        }
        println!("Waiting up to five minutes for the local callback...");
        io::stdout().flush()?;
        Ok(())
    })?;
    println!("ChatGPT provider registered. Select a model in /providers or with --model.");
    Ok(())
}

/// Display the short loopback login URL in the caller's UI (and best-effort open the browser),
/// then receive the callback. The caller must run this function away from an interactive UI thread.
pub fn login_with(show_url: impl FnOnce(&str, bool) -> Result<()>) -> Result<()> {
    let dir = meh_config::global_meh_dir();
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("chatgpt-login.lock"))?;
    lock.lock()?;
    let path = dir.join("config.toml");
    let credentials = KeyringCredentialStore::new();
    ensure_available(&path, &credentials)?;
    let host_id = load_or_create_host_id(&credentials, &dir)?;
    let listener = LoopbackListener::bind()?;
    let attempt = AuthorizationAttempt::new(listener.redirect_uri(), &host_id, None)?;
    let login_url = listener.login_url().to_string();
    let opened = try_open_browser(&login_url);
    show_url(&login_url, opened)?;
    let callback = listener.receive(attempt, Duration::from_secs(300))?;
    let account = callback.exchange_and_store(&credentials, PROVIDER_ID, None)?;
    if !account.plan_usage_enabled {
        credentials
            .delete_secret(PROVIDER_ID)
            .context("Could not remove the incomplete credential")?;
        bail!("The account did not grant ChatGPT plan usage. Sign in again and grant the requested permission.");
    }
    register(&path).context("Sign-in succeeded but provider configuration could not be saved; the credential remains in your keyring")?;
    Ok(())
}

fn ensure_available(path: &Path, store: &dyn CredentialStore) -> Result<()> {
    let config = AppConfig::load_from_path(path)?;
    if config.providers.iter().any(|p| p.id == PROVIDER_ID) {
        bail!("Provider ID '{PROVIDER_ID}' already exists. Remove it before creating a new connection.");
    }
    if store.get_secret(PROVIDER_ID)?.is_some() {
        bail!("A credential for '{PROVIDER_ID}' already exists; it will not be overwritten.");
    }
    Ok(())
}

/// Once tokens have been stored, persist only non-secret provider configuration.
fn register(path: &Path) -> Result<()> {
    let result = (|| -> Result<()> {
        let mut config = AppConfig::load_from_path(path)?;
        if config.providers.iter().any(|p| p.id == PROVIDER_ID) {
            bail!("Provider ID '{PROVIDER_ID}' was registered while sign-in was in progress");
        }
        config.providers.push(ProviderConfig {
            id: PROVIDER_ID.into(),
            display_name: "ChatGPT".into(),
            kind: ProviderKind::ChatGptOAuth,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::OAuthPkce,
            reset_ticket_supported: false,
        });
        if config.general.default_provider.is_none() {
            config.general.default_provider = Some(PROVIDER_ID.into());
        }
        config.save_to_path(path)?;
        Ok(())
    })();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_config::credentials::InMemoryCredentialStore;
    #[test]
    fn saves_provider_metadata_without_secrets_and_refuses_existing_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = InMemoryCredentialStore::default();
        ensure_available(&path, &store).unwrap();
        store.set_secret(PROVIDER_ID, "secret-token").unwrap();
        assert!(ensure_available(&path, &store).is_err());
        register(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("secret-token"));
        let config = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(config.providers[0].kind, ProviderKind::ChatGptOAuth);
        assert_eq!(config.providers[0].auth_method, AuthMethod::OAuthPkce);
        assert_eq!(
            store.get_secret(PROVIDER_ID).unwrap().as_deref(),
            Some("secret-token")
        );
    }
}
