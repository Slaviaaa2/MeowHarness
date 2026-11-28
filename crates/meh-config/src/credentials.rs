use crate::{global_meh_dir, new_tempfile, parent_dir};
use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use meh_core::{MehError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::sync::RwLock;
use zeroize::{Zeroize, Zeroizing};

/// Secure credential store abstraction.
pub trait CredentialStore: Send + Sync {
    fn get_secret(&self, provider_id: &str) -> Result<Option<String>>;
    fn set_secret(&self, provider_id: &str, secret: &str) -> Result<()>;
    fn delete_secret(&self, provider_id: &str) -> Result<()>;
}

/// Ephemeral in-memory credential store for tests and non-persisted sessions.
#[derive(Default)]
pub struct InMemoryCredentialStore {
    secrets: RwLock<HashMap<String, String>>,
}

impl CredentialStore for InMemoryCredentialStore {
    fn get_secret(&self, provider_id: &str) -> Result<Option<String>> {
        let guard = self.secrets.read().map_err(|e| MehError::Credential {
            provider: provider_id.to_string(),
            message: e.to_string(),
        })?;
        Ok(guard.get(provider_id).cloned())
    }

    fn set_secret(&self, provider_id: &str, secret: &str) -> Result<()> {
        let mut guard = self.secrets.write().map_err(|e| MehError::Credential {
            provider: provider_id.to_string(),
            message: e.to_string(),
        })?;
        guard.insert(provider_id.to_string(), secret.to_string());
        Ok(())
    }

    fn delete_secret(&self, provider_id: &str) -> Result<()> {
        let mut guard = self.secrets.write().map_err(|e| MehError::Credential {
            provider: provider_id.to_string(),
            message: e.to_string(),
        })?;
        guard.remove(provider_id);
        Ok(())
    }
}

const KEYRING_SERVICE: &str = "meow-harness";

/// Store provider credentials in the OS keyring under the `meow-harness` service.
#[derive(Default)]
pub struct KeyringCredentialStore;

impl KeyringCredentialStore {
    pub fn new() -> Self {
        Self
    }

    fn entry(provider_id: &str) -> keyring::Result<keyring::Entry> {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            keyring::Entry::new(KEYRING_SERVICE, provider_id)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (KEYRING_SERVICE, provider_id);
            Err(keyring::Error::NoStorageAccess(
                std::io::Error::new(ErrorKind::Unsupported, "No OS keyring backend").into(),
            ))
        }
    }
}

impl CredentialStore for KeyringCredentialStore {
    fn get_secret(&self, provider_id: &str) -> Result<Option<String>> {
        match keyring_outcome(
            provider_id,
            Self::entry(provider_id).and_then(|entry| entry.get_password()),
        )? {
            KeyringOutcome::Success(secret) => Ok(Some(secret)),
            KeyringOutcome::Missing => Ok(None),
            KeyringOutcome::Unavailable => {
                Err(credential_error(provider_id, "OS keyring unavailable"))
            }
        }
    }

    fn set_secret(&self, provider_id: &str, secret: &str) -> Result<()> {
        match keyring_outcome(
            provider_id,
            Self::entry(provider_id).and_then(|entry| entry.set_password(secret)),
        )? {
            KeyringOutcome::Success(()) => Ok(()),
            KeyringOutcome::Missing => {
                Err(credential_error(provider_id, "OS keyring entry not found"))
            }
            KeyringOutcome::Unavailable => {
                Err(credential_error(provider_id, "OS keyring unavailable"))
            }
        }
    }

    fn delete_secret(&self, provider_id: &str) -> Result<()> {
        match keyring_outcome(
            provider_id,
            Self::entry(provider_id).and_then(|entry| entry.delete_credential()),
        )? {
            KeyringOutcome::Success(()) | KeyringOutcome::Missing => Ok(()),
            KeyringOutcome::Unavailable => {
                Err(credential_error(provider_id, "OS keyring unavailable"))
            }
        }
    }
}

enum KeyringOutcome<T> {
    Success(T),
    Missing,
    Unavailable,
}

fn keyring_outcome<T>(provider_id: &str, outcome: keyring::Result<T>) -> Result<KeyringOutcome<T>> {
    match outcome {
        Ok(value) => Ok(KeyringOutcome::Success(value)),
        Err(keyring::Error::NoEntry) => Ok(KeyringOutcome::Missing),
        Err(keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_)) => {
            Ok(KeyringOutcome::Unavailable)
        }
        // Some keyring errors carry the raw secret bytes or backend-provided text.
        Err(_) => Err(credential_error(provider_id, "OS keyring operation failed")),
    }
}

fn credential_error(provider_id: &str, message: &str) -> MehError {
    MehError::Credential {
        provider: provider_id.to_owned(),
        message: message.to_owned(),
    }
}

// Version 1 stores the magic/version, 16-byte salt, 12-byte nonce, and AES-GCM
// ciphertext with its authentication tag, in that order.
const VAULT_MAGIC: &[u8] = b"MEHVAULT\x01";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = VAULT_MAGIC.len() + SALT_LEN + NONCE_LEN;

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
struct VaultEntries(HashMap<String, Option<String>>);

impl VaultEntries {
    fn replace(&mut self, provider_id: &str, entry: Option<Option<String>>) -> bool {
        let previous = match entry {
            Some(entry) => self.0.insert(provider_id.to_owned(), entry),
            None => self.0.remove(provider_id),
        };
        let present = previous.is_some();
        if let Some(Some(mut secret)) = previous {
            secret.zeroize();
        }
        present
    }
}

impl Drop for VaultEntries {
    fn drop(&mut self) {
        for secret in self.0.values_mut().flatten() {
            secret.zeroize();
        }
    }
}

/// An Argon2id + AES-256-GCM vault protected by a caller-supplied passphrase.
/// Supply the same passphrase when reopening the file.
pub struct EncryptedFileCredentialStore {
    path: PathBuf,
    passphrase: Zeroizing<Vec<u8>>,
}

impl EncryptedFileCredentialStore {
    pub fn new(path: impl Into<PathBuf>, passphrase: impl AsRef<[u8]>) -> Result<Self> {
        let passphrase = passphrase.as_ref();
        if passphrase.is_empty() {
            return Err(credential_error("vault", "A vault passphrase is required"));
        }
        Ok(Self {
            path: path.into(),
            passphrase: Zeroizing::new(passphrase.to_vec()),
        })
    }

    pub fn for_user(passphrase: impl AsRef<[u8]>) -> Result<Self> {
        Self::new(global_meh_dir().join("credentials.enc"), passphrase)
    }

    fn load(&self, provider_id: &str) -> Result<VaultEntries> {
        let data = match fs::read(&self.path) {
            Ok(data) => data,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(VaultEntries::default()),
            Err(error) => return Err(error.into()),
        };
        if data.len() < HEADER_LEN + TAG_LEN || !data.starts_with(VAULT_MAGIC) {
            return Err(credential_error(
                provider_id,
                "Invalid credential vault format",
            ));
        }
        let (header, ciphertext) = data.split_at(HEADER_LEN);
        let (salt, nonce) = header[VAULT_MAGIC.len()..].split_at(SALT_LEN);
        let plaintext = self
            .cipher(provider_id, salt)?
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: header,
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| {
                credential_error(provider_id, "Could not authenticate credential vault")
            })?;
        serde_json::from_slice(&plaintext)
            .map_err(|_| credential_error(provider_id, "Invalid credential vault contents"))
    }

    fn save(&self, provider_id: &str, entries: &VaultEntries) -> Result<()> {
        let plaintext =
            Zeroizing::new(serde_json::to_vec(entries).map_err(|_| {
                credential_error(provider_id, "Could not serialize credential vault")
            })?);
        let mut header = [0_u8; HEADER_LEN];
        let (magic, randomness) = header.split_at_mut(VAULT_MAGIC.len());
        magic.copy_from_slice(VAULT_MAGIC);
        OsRng
            .try_fill_bytes(randomness)
            .map_err(|_| credential_error(provider_id, "Could not generate vault randomness"))?;
        let (salt, nonce) = header[VAULT_MAGIC.len()..].split_at(SALT_LEN);
        let ciphertext = self
            .cipher(provider_id, salt)?
            .encrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: &plaintext,
                    aad: &header,
                },
            )
            .map_err(|_| credential_error(provider_id, "Could not encrypt credential vault"))?;

        let mut file = new_tempfile(&self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&header)?;
        file.write_all(&ciphertext)?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }

    fn cipher(&self, provider_id: &str, salt: &[u8]) -> Result<Aes256Gcm> {
        let mut key = Zeroizing::new([0_u8; 32]);
        Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::DEFAULT)
            .hash_password_into(&self.passphrase, salt, key.as_mut())
            .map_err(|_| credential_error(provider_id, "Could not derive credential vault key"))?;
        Aes256Gcm::new_from_slice(key.as_ref())
            .map_err(|_| credential_error(provider_id, "Invalid credential vault key"))
    }

    fn update(
        &self,
        provider_id: &str,
        change: impl FnOnce(&mut VaultEntries) -> Result<bool>,
    ) -> Result<()> {
        // Lock a separate file so the lock survives atomic replacement of the vault.
        fs::create_dir_all(parent_dir(&self.path))?;
        let lock_path = self.path.with_added_extension("lock");
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.lock()?;
        let mut entries = self.load(provider_id)?;
        if change(&mut entries)? {
            self.save(provider_id, &entries)?;
        }
        Ok(())
    }
}

impl CredentialStore for EncryptedFileCredentialStore {
    fn get_secret(&self, provider_id: &str) -> Result<Option<String>> {
        let entries = self.load(provider_id)?;
        Ok(entries.0.get(provider_id).cloned().flatten())
    }

    fn set_secret(&self, provider_id: &str, secret: &str) -> Result<()> {
        self.update(provider_id, |entries| {
            entries.replace(provider_id, Some(Some(secret.to_owned())));
            Ok(true)
        })
    }

    fn delete_secret(&self, provider_id: &str) -> Result<()> {
        self.update(
            provider_id,
            |entries| Ok(entries.replace(provider_id, None)),
        )
    }
}

/// Prefer the OS keyring for writes and use an encrypted vault when it is unavailable.
///
/// A fallback write or deletion takes precedence over older keyring data until
/// a later write or deletion for the same provider succeeds in the keyring.
pub struct CompositeCredentialStore {
    fallback: EncryptedFileCredentialStore,
}

pub type DefaultCredentialStore = CompositeCredentialStore;

impl CompositeCredentialStore {
    /// Use the vault at `~/.meh/credentials.enc` with a caller-supplied passphrase.
    pub fn new(passphrase: impl AsRef<[u8]>) -> Result<Self> {
        Ok(Self::with_fallback(EncryptedFileCredentialStore::for_user(
            passphrase,
        )?))
    }

    pub fn with_fallback(fallback: EncryptedFileCredentialStore) -> Self {
        Self { fallback }
    }

    fn get_with_keyring(
        &self,
        provider_id: &str,
        read: impl FnOnce() -> keyring::Result<String>,
    ) -> Result<Option<String>> {
        let entries = self.fallback.load(provider_id)?;
        if let Some(secret) = entries.0.get(provider_id) {
            return Ok(secret.clone());
        }

        match keyring_outcome(provider_id, read())? {
            KeyringOutcome::Success(secret) => Ok(Some(secret)),
            KeyringOutcome::Missing | KeyringOutcome::Unavailable => Ok(None),
        }
    }

    fn update_with_keyring(
        &self,
        provider_id: &str,
        secret: Option<&str>,
        write: impl FnOnce() -> keyring::Result<()>,
    ) -> Result<()> {
        self.fallback.update(provider_id, |entries| {
            match keyring_outcome(provider_id, write())? {
                KeyringOutcome::Success(()) => Ok(entries.replace(provider_id, None)),
                KeyringOutcome::Missing if secret.is_none() => {
                    Ok(entries.replace(provider_id, None))
                }
                KeyringOutcome::Missing => {
                    Err(credential_error(provider_id, "OS keyring entry not found"))
                }
                KeyringOutcome::Unavailable => {
                    // Keep an encrypted tombstone for deletions made while the
                    // keyring is offline so old credentials cannot reappear.
                    entries.replace(provider_id, Some(secret.map(str::to_owned)));
                    Ok(true)
                }
            }
        })
    }
}

impl CredentialStore for CompositeCredentialStore {
    fn get_secret(&self, provider_id: &str) -> Result<Option<String>> {
        self.get_with_keyring(provider_id, || {
            KeyringCredentialStore::entry(provider_id)?.get_password()
        })
    }

    fn set_secret(&self, provider_id: &str, secret: &str) -> Result<()> {
        self.update_with_keyring(provider_id, Some(secret), || {
            KeyringCredentialStore::entry(provider_id)?.set_password(secret)
        })
    }

    fn delete_secret(&self, provider_id: &str) -> Result<()> {
        self.update_with_keyring(provider_id, None, || {
            KeyringCredentialStore::entry(provider_id)?.delete_credential()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSPHRASE: &str = "fixture passphrase";
    const SECRET: &str = "fixture provider secret — 東京";

    fn vault(path: &std::path::Path) -> EncryptedFileCredentialStore {
        EncryptedFileCredentialStore::new(path, PASSPHRASE).unwrap()
    }

    #[test]
    fn encrypted_store_round_trips_reopens_and_deletes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nested/credentials.enc");
        let store = vault(&path);
        assert_eq!(store.get_secret("one").unwrap(), None);
        store.delete_secret("missing").unwrap();
        assert!(!path.exists());

        store.set_secret("one", SECRET).unwrap();
        let initial = fs::read(&path).unwrap();
        assert!(initial.starts_with(VAULT_MAGIC));
        for text in [SECRET, PASSPHRASE] {
            assert!(!initial
                .windows(text.len())
                .any(|window| window == text.as_bytes()));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let reopened = vault(&path);
        assert_eq!(reopened.get_secret("one").unwrap().as_deref(), Some(SECRET));
        reopened.set_secret("one", SECRET).unwrap();
        assert_ne!(
            fs::read(&path).unwrap()[..HEADER_LEN],
            initial[..HEADER_LEN]
        );
        store.set_secret("two", "second").unwrap();
        reopened.delete_secret("one").unwrap();
        assert_eq!(store.get_secret("one").unwrap(), None);
        assert_eq!(store.get_secret("two").unwrap().as_deref(), Some("second"));
    }

    #[test]
    fn encrypted_store_rejects_wrong_password_and_corruption() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("credentials.enc");
        let store = vault(&path);
        assert!(EncryptedFileCredentialStore::new(&path, "").is_err());
        store.set_secret("one", SECRET).unwrap();

        let wrong = EncryptedFileCredentialStore::new(&path, "wrong").unwrap();
        assert!(wrong.get_secret("one").is_err());
        let original = fs::read(&path).unwrap();
        assert!(wrong.set_secret("one", "replacement").is_err());
        assert_eq!(fs::read(&path).unwrap(), original);

        let mut tampered = original;
        *tampered.last_mut().unwrap() ^= 1;
        fs::write(&path, &tampered).unwrap();
        assert!(store.delete_secret("one").is_err());
        assert_eq!(fs::read(&path).unwrap(), tampered);
        fs::write(&path, VAULT_MAGIC).unwrap();
        assert!(store.get_secret("one").is_err());
    }

    #[test]
    fn concurrent_writers_keep_both_updates() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("credentials.enc");
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for provider in ["first", "second"] {
                let (path, start) = (&path, &start);
                scope.spawn(move || {
                    let store = vault(path);
                    start.wait();
                    store.set_secret(provider, SECRET).unwrap();
                });
            }
        });
        let store = vault(&path);
        assert_eq!(store.get_secret("first").unwrap().as_deref(), Some(SECRET));
        assert_eq!(store.get_secret("second").unwrap().as_deref(), Some(SECRET));
    }

    fn unavailable<T>() -> keyring::Result<T> {
        Err(keyring::Error::NoStorageAccess(
            std::io::Error::new(ErrorKind::NotConnected, "test keyring unavailable").into(),
        ))
    }

    #[test]
    fn composite_preserves_updates_and_deletions_across_keyring_outages() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("credentials.enc");
        let store = CompositeCredentialStore::with_fallback(vault(&path));

        store
            .update_with_keyring("one", Some("old"), || Ok(()))
            .unwrap();
        assert!(!path.exists());
        assert_eq!(
            store
                .get_with_keyring("one", || Ok("old".into()))
                .unwrap()
                .as_deref(),
            Some("old")
        );
        assert_eq!(
            store
                .get_with_keyring("missing", || Err(keyring::Error::NoEntry))
                .unwrap(),
            None
        );

        store
            .update_with_keyring("one", Some(SECRET), unavailable)
            .unwrap();
        assert_eq!(
            store
                .get_with_keyring("one", unavailable)
                .unwrap()
                .as_deref(),
            Some(SECRET)
        );
        assert_eq!(
            store
                .get_with_keyring("one", || Ok("old".into()))
                .unwrap()
                .as_deref(),
            Some(SECRET)
        );
        store.update_with_keyring("one", None, unavailable).unwrap();

        let reopened = CompositeCredentialStore::with_fallback(vault(&path));
        assert_eq!(
            reopened
                .get_with_keyring("one", || Ok("old".into()))
                .unwrap(),
            None
        );
        reopened
            .update_with_keyring("one", None, || Err(keyring::Error::NoEntry))
            .unwrap();
        assert_eq!(
            reopened
                .get_with_keyring("one", || Err(keyring::Error::NoEntry))
                .unwrap(),
            None
        );
        reopened
            .update_with_keyring("one", Some("new"), || Ok(()))
            .unwrap();
        assert_eq!(
            reopened
                .get_with_keyring("one", || Ok("new".into()))
                .unwrap()
                .as_deref(),
            Some("new")
        );
    }

    #[test]
    fn unexpected_keyring_errors_are_redacted_and_do_not_trigger_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("credentials.enc");
        let store = CompositeCredentialStore::with_fallback(vault(&path));
        let error = store
            .get_with_keyring("one", || {
                Err(keyring::Error::BadEncoding(SECRET.as_bytes().to_vec()))
            })
            .unwrap_err();
        assert!(!error.to_string().contains(SECRET));
        assert!(!format!("{error:?}").contains(SECRET));

        let result = store.update_with_keyring("one", Some(SECRET), || {
            Err(keyring::Error::Invalid("credential".into(), SECRET.into()))
        });
        assert!(result.is_err());
        assert!(!path.exists());
    }
}
