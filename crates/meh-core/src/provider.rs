use serde::{Deserialize, Serialize};

/// Supported provider integration pathways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenAiCompat,
    AnthropicCompat,
    ClaudeCli,
    ChatGptOAuth,
    CodexCli,
    #[serde(alias = "opencode", alias = "opencode_cli")]
    OpenCodeCli,
    Grok,
    Gemini,
    AcpAgent,
    CustomCli,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAiCompat => "OpenAI-Compat",
            Self::AnthropicCompat => "Anthropic-Compat",
            Self::ClaudeCli => "Claude CLI/SDK",
            Self::ChatGptOAuth => "ChatGPT (Sign in)",
            Self::CodexCli => "Codex CLI",
            Self::OpenCodeCli => "OpenCode CLI",
            Self::Grok => "Grok (xAI)",
            Self::Gemini => "Gemini",
            Self::AcpAgent => "ACP Agent",
            Self::CustomCli => "Custom CLI",
        }
    }
}

/// Authentication mechanism for a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    ApiKey,
    OAuthPkce,
    DeviceCode,
    CliSession,
    None,
}

/// Registered provider configuration (secrets stored separately in `CredentialStore`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub display_name: String,
    pub kind: ProviderKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_auth_method")]
    pub auth_method: AuthMethod,
    #[serde(default)]
    pub reset_ticket_supported: bool,
}

fn default_true() -> bool {
    true
}

fn default_auth_method() -> AuthMethod {
    AuthMethod::ApiKey
}

/// Live availability status of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderStatus {
    Ready,
    RateLimited {
        window: String,
        remaining_secs: Option<u64>,
        reset_at_unix: Option<i64>,
        reason: Option<String>,
    },
    AuthExpired {
        reason: String,
    },
    Offline {
        reason: String,
    },
    Disabled,
}

impl ProviderStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

/// Startup comparison result highlighting recovery since the previous session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupProviderState {
    Ready,
    RecoveredSinceLastSession {
        previous_window: String,
    },
    StillRateLimited {
        window: String,
        remaining_secs: Option<u64>,
        has_reset_ticket: bool,
    },
    NewlyRateLimited {
        window: String,
        remaining_secs: Option<u64>,
    },
    NeedsAttention(String),
}

/// Metadata for a model exposed by a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: Option<String>,
    pub context_window: Option<u32>,
    pub supports_tools: bool,
    pub supports_vision: bool,
    pub supports_reasoning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<crate::model_catalog::ModelPricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}
