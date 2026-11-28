use thiserror::Error;

/// Unified domain error type for Meow Harness libraries.
#[derive(Debug, Error)]
pub enum MehError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("credential error for provider '{provider}': {message}")]
    Credential { provider: String, message: String },

    #[error("provider '{provider}' unavailable: {message}")]
    ProviderUnavailable { provider: String, message: String },

    #[error("provider '{provider}' rate limited (resets in {retry_after_secs:?}s): {message}")]
    RateLimited {
        provider: String,
        retry_after_secs: Option<u64>,
        message: String,
    },

    #[error("storage error: {0}")]
    Storage(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("operation interrupted by user")]
    Interrupted,

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, MehError>;
