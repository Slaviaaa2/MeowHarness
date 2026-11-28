use serde::{Deserialize, Serialize};

/// Retention lifetime for a user-supplied secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretScope {
    /// Automatically zeroized and removed immediately after the next shell command completes.
    #[default]
    Once,
    /// Kept in zeroized memory for the current `meh` session only.
    Session,
    /// Encrypted in `CredentialStore` (OS keyring with encrypted local fallback) across sessions.
    Persistent,
}

impl SecretScope {
    pub const ALL: [Self; 3] = [Self::Once, Self::Session, Self::Persistent];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "once" | "single" | "ephemeral" => Some(Self::Once),
            "session" | "temp" | "temporary" => Some(Self::Session),
            "persistent" | "saved" | "permanent" => Some(Self::Persistent),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Once => "Once (next cmd)",
            Self::Session => "Session (memory)",
            Self::Persistent => "Persistent (keyring)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Session => "session",
            Self::Persistent => "persistent",
        }
    }

    pub fn cycle_next(self) -> Self {
        match self {
            Self::Once => Self::Session,
            Self::Session => Self::Persistent,
            Self::Persistent => Self::Once,
        }
    }

    pub fn cycle_prev(self) -> Self {
        match self {
            Self::Once => Self::Persistent,
            Self::Session => Self::Once,
            Self::Persistent => Self::Session,
        }
    }
}

/// How a secret is delivered to child processes spawned by the `shell` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretDelivery {
    /// Passed as an environment variable `MEH_SECRET_<NAME>` to shell child processes.
    #[default]
    Env,
    /// Written to a private `0600` temporary file whose path is exposed via `MEH_SECRET_FILE_<NAME>`.
    File,
}

impl SecretDelivery {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "env" | "environment" => Some(Self::Env),
            "file" | "stdin" => Some(Self::File),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::File => "file",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Env => Self::File,
            Self::File => Self::Env,
        }
    }
}

/// Non-secret metadata describing a registered secret (never contains the secret value).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretMetadata {
    pub name: String,
    pub env_var: String,
    pub scope: SecretScope,
    pub delivery: SecretDelivery,
    pub active_in_session: bool,
    pub prompt: String,
}

/// Validate a secret identifier (`[A-Za-z0-9_-]{1,64}`, not starting with `__`).
pub fn validate_secret_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && !trimmed.starts_with("__")
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// Normalize a secret identifier to lowercase canonical form.
pub fn normalize_secret_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// Compute the child-process environment variable name for a secret.
pub fn secret_env_var(name: &str, delivery: SecretDelivery) -> String {
    let upper: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    match delivery {
        SecretDelivery::Env => format!("MEH_SECRET_{upper}"),
        SecretDelivery::File => format!("MEH_SECRET_FILE_{upper}"),
    }
}

/// Key under which a persistent secret is saved in `CredentialStore`.
pub fn secret_store_key(name: &str) -> String {
    format!("secret:{}", normalize_secret_name(name))
}

/// Key under which the list of persistent secret names is indexed in `CredentialStore`.
pub const SECRET_INDEX_KEY: &str = "secret:__index__";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_and_formats_env_vars() {
        assert!(validate_secret_name("sudo_password"));
        assert!(validate_secret_name("npm-token-1"));
        assert!(!validate_secret_name(""));
        assert!(!validate_secret_name("__index__"));
        assert!(!validate_secret_name("bad name"));
        assert_eq!(
            secret_env_var("sudo-password", SecretDelivery::Env),
            "MEH_SECRET_SUDO_PASSWORD"
        );
        assert_eq!(
            secret_env_var("sudo-password", SecretDelivery::File),
            "MEH_SECRET_FILE_SUDO_PASSWORD"
        );
    }
}
