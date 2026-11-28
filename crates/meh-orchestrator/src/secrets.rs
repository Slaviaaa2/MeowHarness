//! Zero-exposure secret vault for injecting temporary or persistent credentials into shell
//! commands without ever exposing secret values to the LLM context or logs.
use meh_config::credentials::CredentialStore;
use meh_core::{
    normalize_secret_name, secret_env_var, secret_store_key, validate_secret_name, SecretDelivery,
    SecretMetadata, SecretScope, SECRET_INDEX_KEY,
};
use std::{
    collections::BTreeMap,
    io::{self, Seek, Write},
    path::PathBuf,
    sync::Arc,
};
use tempfile::NamedTempFile;
use zeroize::{Zeroize, Zeroizing};

/// Request surfaced to the host UI when an agent calls `request_secret`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretPromptRequest {
    pub name: String,
    pub prompt: String,
    pub suggested_scope: SecretScope,
    pub delivery: SecretDelivery,
    pub has_stored_persistent: bool,
}

/// User response to a `SecretPromptRequest`. Never printed in debug logs.
pub enum SecretGrant {
    /// User entered a secret value directly in the masked UI prompt.
    Provided {
        value: Zeroizing<String>,
        scope: SecretScope,
        delivery: SecretDelivery,
    },
    /// User approved reusing an existing persistent secret from `CredentialStore`.
    UseStored { delivery: SecretDelivery },
    /// User declined the request.
    Declined,
}

impl std::fmt::Debug for SecretGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provided {
                scope, delivery, ..
            } => f
                .debug_struct("SecretGrant::Provided")
                .field("value", &"[redacted]")
                .field("scope", scope)
                .field("delivery", delivery)
                .finish(),
            Self::UseStored { delivery } => f
                .debug_struct("SecretGrant::UseStored")
                .field("delivery", delivery)
                .finish(),
            Self::Declined => write!(f, "SecretGrant::Declined"),
        }
    }
}

struct StoredEntry {
    value: Zeroizing<String>,
    scope: SecretScope,
    delivery: SecretDelivery,
    prompt: String,
}

/// Temporary file holding a `delivery = file` secret for the duration of a single shell command.
/// Overwritten with zeros before unlinking on drop.
struct EphemeralSecretFile {
    file: Option<NamedTempFile>,
    len: usize,
}

impl EphemeralSecretFile {
    fn create(secret: &str) -> io::Result<(Self, PathBuf)> {
        let mut temp = NamedTempFile::new()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            temp.as_file().set_permissions(perms)?;
        }
        let mut payload = Zeroizing::new(secret.to_string());
        if !payload.ends_with('\n') {
            payload.push('\n');
        }
        temp.as_file_mut().write_all(payload.as_bytes())?;
        temp.as_file_mut().flush()?;
        let path = temp.path().to_path_buf();
        let len = payload.len();
        Ok((
            Self {
                file: Some(temp),
                len,
            },
            path,
        ))
    }
}

impl Drop for EphemeralSecretFile {
    fn drop(&mut self) {
        if let Some(mut temp) = self.file.take() {
            if temp.as_file_mut().rewind().is_ok() {
                let zeros = vec![0u8; self.len.max(64)];
                let _ = temp.as_file_mut().write_all(&zeros);
                let _ = temp.as_file_mut().flush();
            }
            let _ = temp.close();
        }
    }
}

/// Immutable snapshot of active secrets, safe to share with worker threads.
#[derive(Clone, Default)]
pub struct SecretRedactor(Arc<Vec<Zeroizing<String>>>);

impl std::fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretRedactor")
            .field("values", &"[redacted]")
            .finish()
    }
}

impl SecretRedactor {
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for value in self.0.iter() {
            let raw = value.as_str();
            if raw.len() >= 2 {
                out = out.replace(raw, "[REDACTED]");
            }
            let trimmed = raw.trim();
            if trimmed.len() >= 2 && trimmed != raw {
                out = out.replace(trimmed, "[REDACTED]");
            }
        }
        out
    }
    pub(crate) fn safe_prefix(&self, text: &str, mut boundary: usize) -> usize {
        boundary = boundary.min(text.len());
        while !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        for value in self.0.iter() {
            for secret in [value.as_str(), value.trim()] {
                if secret.len() < 2 {
                    continue;
                }
                for (start, _) in text.match_indices(secret) {
                    if start < boundary && start + secret.len() > boundary {
                        boundary = start;
                    }
                }
            }
        }
        boundary
    }
    pub fn max_secret_len(&self) -> usize {
        self.0.iter().map(|v| v.len()).max().unwrap_or(0)
    }
}

/// Environment bindings prepared for a single child command invocation.
pub struct ShellSecretEnv {
    envs: Vec<(String, Zeroizing<String>)>,
    _files: Vec<EphemeralSecretFile>,
    once_keys: Vec<String>,
}

impl ShellSecretEnv {
    pub fn apply(&self, command: &mut std::process::Command) {
        for (key, value) in &self.envs {
            command.env(key, value.as_str());
        }
    }

    pub fn expire_once(&self, vault: &mut SecretVault) {
        for key in &self.once_keys {
            vault.entries.remove(key);
        }
    }

    pub fn consume_once(self, vault: &mut SecretVault) {
        self.expire_once(vault);
        // `_files` drops here, zeroizing and removing all temp files.
    }
}

/// Holds active temporary secrets in zeroized memory and optional persistent secrets in a
/// `CredentialStore`. Values are never returned to agents or included in logs.
#[derive(Default)]
pub struct SecretVault {
    entries: BTreeMap<String, StoredEntry>,
    persistent: Option<Arc<dyn CredentialStore>>,
}

impl SecretVault {
    pub fn new(persistent: Option<Arc<dyn CredentialStore>>) -> Self {
        Self {
            entries: BTreeMap::new(),
            persistent,
        }
    }

    pub fn set_persistent_store(&mut self, store: Arc<dyn CredentialStore>) {
        self.persistent = Some(store);
    }

    /// Store a secret in the vault (and persist to `CredentialStore` when `scope == Persistent`).
    pub fn store(
        &mut self,
        name: &str,
        value: impl Into<String>,
        scope: SecretScope,
        delivery: SecretDelivery,
        prompt: impl Into<String>,
    ) -> io::Result<SecretMetadata> {
        if !validate_secret_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid secret name; use ASCII letters, digits, _ or -",
            ));
        }
        let mut raw = value.into();
        if raw.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "secret value must not be empty",
            ));
        }
        let canonical = normalize_secret_name(name);
        let prompt = prompt.into();
        if scope == SecretScope::Persistent {
            let store = self.persistent.as_ref().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "persistent credential store is unavailable",
                )
            })?;
            store
                .set_secret(&secret_store_key(&canonical), &raw)
                .map_err(|e| io::Error::other(e.to_string()))?;
            self.index_add(&canonical)?;
        }
        let secret_value = Zeroizing::new(std::mem::take(&mut raw));
        raw.zeroize();
        self.entries.insert(
            canonical.clone(),
            StoredEntry {
                value: secret_value,
                scope,
                delivery,
                prompt: prompt.clone(),
            },
        );
        Ok(SecretMetadata {
            env_var: secret_env_var(&canonical, delivery),
            name: canonical,
            scope,
            delivery,
            active_in_session: true,
            prompt,
        })
    }

    /// Check whether a persistent secret with `name` exists in `CredentialStore`.
    pub fn has_persistent(&self, name: &str) -> bool {
        if !validate_secret_name(name) {
            return false;
        }
        let Some(store) = &self.persistent else {
            return false;
        };
        store
            .get_secret(&secret_store_key(name))
            .ok()
            .flatten()
            .is_some()
    }

    /// Activate an existing persistent secret in the current session without returning its value.
    pub fn activate_persistent(
        &mut self,
        name: &str,
        delivery: SecretDelivery,
        prompt: impl Into<String>,
    ) -> io::Result<SecretMetadata> {
        if !validate_secret_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid secret name",
            ));
        }
        let canonical = normalize_secret_name(name);
        let store = self.persistent.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "persistent credential store is unavailable",
            )
        })?;
        let Some(value) = store
            .get_secret(&secret_store_key(&canonical))
            .map_err(|e| io::Error::other(e.to_string()))?
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no persistent secret stored under this name",
            ));
        };
        let prompt = prompt.into();
        self.entries.insert(
            canonical.clone(),
            StoredEntry {
                value: Zeroizing::new(value),
                scope: SecretScope::Persistent,
                delivery,
                prompt: prompt.clone(),
            },
        );
        Ok(SecretMetadata {
            env_var: secret_env_var(&canonical, delivery),
            name: canonical,
            scope: SecretScope::Persistent,
            delivery,
            active_in_session: true,
            prompt,
        })
    }

    /// Delete a secret from both session memory and persistent storage.
    pub fn delete(&mut self, name: &str) -> io::Result<bool> {
        let canonical = normalize_secret_name(name);
        let mut removed = self.entries.remove(&canonical).is_some();
        if let Some(store) = &self.persistent {
            if store
                .get_secret(&secret_store_key(&canonical))
                .ok()
                .flatten()
                .is_some()
            {
                store
                    .delete_secret(&secret_store_key(&canonical))
                    .map_err(|e| io::Error::other(e.to_string()))?;
                let _ = self.index_remove(&canonical);
                removed = true;
            }
        }
        Ok(removed)
    }

    /// List metadata for all active session secrets and indexed persistent secrets (no values).
    pub fn list_metadata(&self) -> Vec<SecretMetadata> {
        let mut by_name: BTreeMap<String, SecretMetadata> = BTreeMap::new();
        for name in self.load_persistent_index() {
            if self.has_persistent(&name) {
                by_name.insert(
                    name.clone(),
                    SecretMetadata {
                        env_var: secret_env_var(&name, SecretDelivery::Env),
                        name,
                        scope: SecretScope::Persistent,
                        delivery: SecretDelivery::Env,
                        active_in_session: false,
                        prompt: "Stored in credential vault".into(),
                    },
                );
            }
        }
        for (name, entry) in &self.entries {
            by_name.insert(
                name.clone(),
                SecretMetadata {
                    name: name.clone(),
                    env_var: secret_env_var(name, entry.delivery),
                    scope: entry.scope,
                    delivery: entry.delivery,
                    active_in_session: true,
                    prompt: entry.prompt.clone(),
                },
            );
        }
        by_name.into_values().collect()
    }

    /// Prepare environment bindings (and `0600` temp files) for a shell command execution.
    pub fn prepare_shell_env(&self) -> io::Result<ShellSecretEnv> {
        let mut envs = Vec::new();
        let mut files = Vec::new();
        let mut once_keys = Vec::new();
        for (name, entry) in &self.entries {
            let env_var = secret_env_var(name, entry.delivery);
            match entry.delivery {
                SecretDelivery::Env => {
                    envs.push((env_var, entry.value.clone()));
                }
                SecretDelivery::File => {
                    let (file, path) = EphemeralSecretFile::create(&entry.value)?;
                    envs.push((env_var, Zeroizing::new(path.to_string_lossy().into_owned())));
                    files.push(file);
                }
            }
            if entry.scope == SecretScope::Once {
                once_keys.push(name.clone());
            }
        }
        Ok(ShellSecretEnv {
            envs,
            _files: files,
            once_keys,
        })
    }

    /// Scrub every active secret value from text returned to the LLM (prevents `echo`/`cat` exfiltration).
    pub fn redact_output(&self, text: &str) -> String {
        self.redactor().redact(text)
    }

    pub fn redactor(&self) -> SecretRedactor {
        SecretRedactor(Arc::new(
            self.entries
                .values()
                .map(|entry| entry.value.clone())
                .collect(),
        ))
    }

    fn load_persistent_index(&self) -> Vec<String> {
        let Some(store) = &self.persistent else {
            return Vec::new();
        };
        let Ok(Some(raw)) = store.get_secret(SECRET_INDEX_KEY) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default()
    }

    fn save_persistent_index(&self, names: &[String]) -> io::Result<()> {
        let Some(store) = &self.persistent else {
            return Ok(());
        };
        let raw = serde_json::to_string(names).map_err(io::Error::other)?;
        store
            .set_secret(SECRET_INDEX_KEY, &raw)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn index_add(&self, name: &str) -> io::Result<()> {
        let mut names = self.load_persistent_index();
        if !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
            names.sort();
            self.save_persistent_index(&names)?;
        }
        Ok(())
    }

    fn index_remove(&self, name: &str) -> io::Result<()> {
        let mut names = self.load_persistent_index();
        let before = names.len();
        names.retain(|existing| existing != name);
        if names.len() != before {
            self.save_persistent_index(&names)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_config::credentials::InMemoryCredentialStore;

    #[test]
    fn redacts_secrets_and_expires_once_scope_after_shell() {
        let mut vault = SecretVault::default();
        let meta = vault
            .store(
                "sudo_password",
                "s3cr3t-pass!",
                SecretScope::Once,
                SecretDelivery::File,
                "sudo for apt",
            )
            .unwrap();
        assert_eq!(meta.env_var, "MEH_SECRET_FILE_SUDO_PASSWORD");
        assert_eq!(
            vault.redact_output("leaked: s3cr3t-pass! done"),
            "leaked: [REDACTED] done"
        );

        let prepared = vault.prepare_shell_env().unwrap();
        let file_path = prepared.envs[0].1.as_str().to_string();
        assert!(std::path::Path::new(&file_path).exists());
        prepared.consume_once(&mut vault);
        assert!(!std::path::Path::new(&file_path).exists());
        assert!(vault.list_metadata().is_empty());
    }

    #[test]
    fn persistent_secret_survives_across_vault_instances_without_exposing_value() {
        let store = Arc::new(InMemoryCredentialStore::default());
        let mut first = SecretVault::new(Some(store.clone()));
        first
            .store(
                "npm_token",
                "npm_live_987654",
                SecretScope::Persistent,
                SecretDelivery::Env,
                "npm publish token",
            )
            .unwrap();

        let mut second = SecretVault::new(Some(store));
        assert!(second.has_persistent("npm_token"));
        let listed = second.list_metadata();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "npm_token");
        assert!(!listed[0].active_in_session);

        let activated = second
            .activate_persistent("npm_token", SecretDelivery::Env, "npm publish")
            .unwrap();
        assert!(activated.active_in_session);
        assert_eq!(activated.env_var, "MEH_SECRET_NPM_TOKEN");
        assert_eq!(
            second.redact_output("tok=npm_live_987654"),
            "tok=[REDACTED]"
        );

        assert!(second.delete("npm_token").unwrap());
        assert!(!second.has_persistent("npm_token"));
    }
}
