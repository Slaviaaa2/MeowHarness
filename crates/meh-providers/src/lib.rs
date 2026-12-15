//! Provider adapters, usage polling, reset tickets, and live rate-limit recovery detection.

pub mod chatgpt_oauth;
pub mod cli;
pub mod compat;
pub mod local_time;
pub mod opencode;
pub use cli::{ClaudeCliAdapter, CodexCliAdapter, GenericCliAdapter};
pub use opencode::OpenCodeCliAdapter;
pub mod reset_credits;
pub use reset_credits::{
    deterministic_request_id, ClaudeUsageClient, CodexUsageClient, ResetCreditCoordinator,
    ResetCreditOutcome,
};
pub mod reset_detector;
pub use compat::{
    AnthropicCompatAdapter, GeminiAdapter, GrokAdapter, OpenAiCompatAdapter, ToolCall,
    GEMINI_DEFAULT_BASE_URL,
};
pub mod usage_service;

use meh_core::{
    ModelInfo, ProviderConfig, ProviderKind, ProviderStatus, Result, TokenUsage, UsageSnapshot,
};
pub use reset_detector::{RecoveryAlert, ResetDetector};

/// Unified completion request sent to any `ProviderAdapter`.
#[derive(Debug, Clone)]
pub struct CompletionRequest {
    pub model: String,
    pub system_prompt: Option<String>,
    pub prompt: String,
}

/// A tool a provider may invoke; `input_schema` is a JSON Schema object.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// A complete conversation, including assistant tool calls and their results.
#[derive(Debug, Clone)]
pub struct ConversationRequest {
    pub model: String,
    pub system_prompt: Option<String>,
    pub messages: Vec<ConversationMessage>,
}

/// Serializable so front-ends can persist a session's history and resume it later.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ConversationMessage {
    User {
        text: String,
    },
    /// One assistant turn. `text` and `tool_calls` are the portable form every adapter can
    /// replay, so a conversation survives switching providers or models mid-session.
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
        /// Opaque continuation items replayed only to the API family that produced them
        /// (OpenAI Responses output items, Anthropic `thinking` blocks); others ignore them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        provider_items: Vec<serde_json::Value>,
    },
    ToolResult {
        tool_call_id: String,
        content: String,
        is_error: bool,
    },
}

/// One incremental piece of a streamed model turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDelta<'a> {
    /// User-visible answer text.
    Text(&'a str),
    /// Model reasoning / thinking text; shown as progress, never stored as answer text.
    Reasoning(&'a str),
}

/// Unified completion response returned by a `ProviderAdapter`.
#[derive(Debug, Clone)]
pub struct CompletionResponse {
    pub text: String,
    pub usage: TokenUsage,
    pub tool_calls: Vec<ToolCall>,
    /// Exact output items, when a provider requires replaying them for continuation.
    pub provider_items: Vec<serde_json::Value>,
}

/// Runtime callbacks and policy context passed to native-session CLI/agent adapters
/// (`ClaudeCli`, `CodexCli`, `CustomCli`, `AcpAgent`).
pub struct NativeTurnContext<'a> {
    pub cwd: Option<&'a std::path::Path>,
    pub policy: &'a meh_core::PermissionPolicy,
    pub effort: meh_core::ReasoningEffort,
    pub cli_tool_mode: meh_core::CliToolMode,
    pub mcp_config_json: Option<&'a str>,
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    pub on_text: &'a mut dyn FnMut(&str),
    pub on_status: &'a mut dyn FnMut(&str),
    pub on_tool: &'a mut dyn FnMut(&str, &str),
    pub approve: &'a mut dyn FnMut(&str, &str) -> bool,
}

/// Core trait implemented by OpenAI-compat, Anthropic-compat, Claude CLI/SDK,
/// Sign in with ChatGPT OAuth, Codex CLI, Grok, ACP, and Custom CLI adapters.
pub trait ProviderAdapter: Send + Sync {
    fn config(&self) -> &ProviderConfig;
    fn id(&self) -> &str {
        &self.config().id
    }
    fn kind(&self) -> ProviderKind {
        self.config().kind
    }
    fn health_check(&self) -> Result<ProviderStatus>;
    fn list_models(&self) -> Result<Vec<ModelInfo>>;
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse>;
    /// Update the active reasoning effort level for subsequent turns on this adapter.
    fn set_effort(&self, _effort: meh_core::ReasoningEffort) {}
    /// Reset any provider-managed native conversation/thread session (called on `/clear`).
    fn reset_session(&self) {}
    /// Execute a turn with full live policy, effort, streaming, tool-event, approval, and cancel hooks.
    fn complete_native_turn(
        &self,
        request: CompletionRequest,
        ctx: &mut NativeTurnContext<'_>,
    ) -> Result<CompletionResponse> {
        self.complete_streamed(request, ctx.on_text)
    }
    /// Deliver text as it becomes available; non-streaming adapters emit once on success.
    fn complete_streamed(
        &self,
        request: CompletionRequest,
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        let response = self.complete(request)?;
        if !response.text.is_empty() {
            callback(&response.text);
        }
        Ok(response)
    }
    /// Stream a structured conversation, including any tool-call rounds.
    fn complete_conversation_streamed(
        &self,
        request: ConversationRequest,
        tools: &[ToolDefinition],
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<CompletionResponse> {
        let response = self.complete_conversation(request, tools)?;
        if !response.text.is_empty() {
            on_delta(StreamDelta::Text(&response.text));
        }
        Ok(response)
    }
    /// Whether this adapter can start execution in a supplied working directory.
    /// This is not an OS sandbox; the provider may still access other paths.
    fn supports_working_directory(&self) -> bool {
        false
    }
    fn complete_in_directory(
        &self,
        _request: CompletionRequest,
        _directory: &std::path::Path,
    ) -> Result<CompletionResponse> {
        Err(meh_core::MehError::ProviderUnavailable {
            provider: self.id().into(),
            message: "working directory selection is unsupported".into(),
        })
    }

    /// Complete a structured conversation. Providers that do not support history report an error.
    fn complete_conversation(
        &self,
        request: ConversationRequest,
        tools: &[ToolDefinition],
    ) -> Result<CompletionResponse> {
        if let [ConversationMessage::User { text }] = request.messages.as_slice() {
            return self.complete_with_tools(
                CompletionRequest {
                    model: request.model,
                    system_prompt: request.system_prompt,
                    prompt: text.clone(),
                },
                tools,
            );
        }
        Err(meh_core::MehError::ProviderUnavailable {
            provider: self.id().into(),
            message: "conversation history is unsupported".into(),
        })
    }
    /// Complete with tool definitions, or return an explicit unsupported error.
    fn complete_with_tools(
        &self,
        request: CompletionRequest,
        tools: &[ToolDefinition],
    ) -> Result<CompletionResponse> {
        if tools.is_empty() {
            return self.complete(request);
        }
        Err(meh_core::MehError::ProviderUnavailable {
            provider: self.id().into(),
            message: "tool definitions are unsupported".into(),
        })
    }
}

/// Optional quota & reset-ticket capability implemented by providers that expose limits.
pub trait UsageTracker: Send + Sync {
    fn fetch_usage(&self) -> Result<UsageSnapshot>;
    fn use_reset_ticket(&self, ticket_id: &str) -> Result<UsageSnapshot>;
}

/// Registry of active provider adapters in the current session.
#[derive(Default)]
pub struct ProviderRegistry {
    configs: Vec<ProviderConfig>,
}

impl ProviderRegistry {
    pub fn from_configs(configs: Vec<ProviderConfig>) -> Self {
        Self { configs }
    }

    pub fn configs(&self) -> &[ProviderConfig] {
        &self.configs
    }

    pub fn find(&self, id: &str) -> Option<&ProviderConfig> {
        self.configs.iter().find(|p| p.id == id)
    }
}

pub mod acp;
pub use acp::AcpAgentAdapter;
