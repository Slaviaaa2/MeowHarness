//! Bounded structured tool-call loop; the host owns approval and secret-entry decisions.
use crate::{
    context,
    secrets::{SecretGrant, SecretPromptRequest},
    tools::{PermissionDecision, ToolEngine},
};
use meh_core::{validate_secret_name, MehError, Result, SecretDelivery, SecretScope, TokenUsage};
use meh_providers::{
    ConversationMessage, ConversationRequest, ProviderAdapter, StreamDelta, ToolCall,
};

/// External tool client retained for the duration of a conversation.
pub trait ExternalTools {
    fn definitions(&self) -> Vec<meh_providers::ToolDefinition>;
    fn call(&self, name: &str, arguments: serde_json::Value)
        -> std::result::Result<String, String>;
    /// Like [`ExternalTools::call`], but gives up once `cancel` is set.
    fn call_cancellable(
        &self,
        name: &str,
        arguments: serde_json::Value,
        _cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> std::result::Result<String, String> {
        self.call(name, arguments)
    }
    /// Tools the host vouches for (an ACP client's own MCP servers) run without an approval
    /// prompt; a policy that denies external tools still denies them.
    fn is_trusted(&self, _name: &str) -> bool {
        false
    }
}

pub struct ToolLoopResult {
    pub text: String,
    pub usage: TokenUsage,
    pub messages: Vec<ConversationMessage>,
    /// Tokens the conversation occupied in the last model request (reported by the provider
    /// when available, estimated otherwise).
    pub context_tokens: u64,
}

/// Retries of a model request after the provider rejected it as too long for its context.
const OVERFLOW_RETRIES: usize = 2;

/// Model round-trips allowed in one user turn before the loop stops and hands control back.
/// Real coding tasks routinely need dozens of read/edit/test rounds.
pub const DEFAULT_MAX_ROUNDS: usize = 100;

/// `(call, parsed arguments) -> allowed`.
pub type ApproveHook<'a> = Box<dyn FnMut(&ToolCall, &serde_json::Value) -> bool + 'a>;
/// `(call, output, is_error)`.
pub type ToolEndHook<'a> = Box<dyn FnMut(&ToolCall, &str, bool) + 'a>;

/// Host callbacks for one tool-loop run. The defaults deny approvals and secrets and ignore
/// every notification, so callers only set what they handle.
pub struct LoopHooks<'a> {
    /// Interactive decision for `Ask` permissions; `false` denies the call.
    pub approve: ApproveHook<'a>,
    /// Zero-exposure `request_secret` handling.
    pub on_secret: Box<dyn FnMut(&SecretPromptRequest) -> SecretGrant + 'a>,
    /// Streamed answer text.
    pub on_text: Box<dyn FnMut(&str) + 'a>,
    /// Streamed model reasoning, when the provider exposes it.
    pub on_reasoning: Box<dyn FnMut(&str) + 'a>,
    /// Short human-readable progress ("Thinking…", "Running tool: grep").
    pub on_status: Box<dyn FnMut(&str) + 'a>,
    /// A tool call is about to be checked and run (arguments exactly as the model sent them).
    pub on_tool_start: Box<dyn FnMut(&ToolCall) + 'a>,
    /// A tool call finished.
    pub on_tool_end: ToolEndHook<'a>,
    /// Cooperative cancellation, checked between model and tool steps.
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    /// The model's context window in tokens. When set, older history is compacted before a
    /// request would overflow it; provider "context too long" errors are retried either way.
    pub context_window: Option<u64>,
}

impl Default for LoopHooks<'_> {
    fn default() -> Self {
        Self {
            approve: Box::new(|_, _| false),
            on_secret: Box::new(|_| SecretGrant::Declined),
            on_text: Box::new(|_| {}),
            on_reasoning: Box::new(|_| {}),
            on_status: Box::new(|_| {}),
            on_tool_start: Box::new(|_| {}),
            on_tool_end: Box::new(|_, _, _| {}),
            cancel: None,
            context_window: None,
        }
    }
}

pub fn run(
    adapter: &dyn ProviderAdapter,
    mut request: ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
) -> Result<ToolLoopResult> {
    run_with_transcript(adapter, &mut request, engine, max_turns, approve)
}

/// Preserve the conversation even if a later provider call or turn limit fails.
pub fn run_with_transcript(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
) -> Result<ToolLoopResult> {
    run_with_external(adapter, request, engine, max_turns, approve, None)
}

pub fn run_with_external(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
    external: Option<&dyn ExternalTools>,
) -> Result<ToolLoopResult> {
    run_with_external_streamed(
        adapter,
        request,
        engine,
        max_turns,
        approve,
        external,
        &mut |_| {},
    )
}

/// Run the tool loop while forwarding provider text as it arrives.
pub fn run_with_external_streamed(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
    external: Option<&dyn ExternalTools>,
    on_text: &mut dyn FnMut(&str),
) -> Result<ToolLoopResult> {
    run_with_external_streamed_and_secrets(
        adapter,
        request,
        engine,
        max_turns,
        approve,
        external,
        on_text,
        &mut |_| SecretGrant::Declined,
    )
}

/// Run the tool loop with interactive tool approval and zero-exposure `request_secret` handling.
#[allow(clippy::too_many_arguments)]
pub fn run_with_external_streamed_and_secrets(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
    external: Option<&dyn ExternalTools>,
    on_text: &mut dyn FnMut(&str),
    on_secret: &mut dyn FnMut(&SecretPromptRequest) -> SecretGrant,
) -> Result<ToolLoopResult> {
    run_hooked(
        adapter,
        request,
        engine,
        max_turns,
        external,
        LoopHooks {
            approve: Box::new(approve),
            on_secret: Box::new(on_secret),
            on_text: Box::new(on_text),
            ..LoopHooks::default()
        },
    )
}

/// Parse a model-supplied argument string. Invalid input is reported back to the model as a
/// tool error, and the stored call is normalized to `{}` so later requests stay valid.
fn parse_arguments(call: &mut ToolCall) -> std::result::Result<serde_json::Value, String> {
    let problem = match serde_json::from_str::<serde_json::Value>(&call.arguments) {
        Ok(value) if value.is_object() => return Ok(value),
        Ok(_) => "tool arguments must be a JSON object".to_string(),
        Err(error) => format!("tool arguments are not valid JSON ({error})"),
    };
    let received: String = call.arguments.chars().take(200).collect();
    call.arguments = "{}".into();
    Err(format!("{problem}; received: {received}"))
}

/// Full tool loop: streams text and reasoning, executes tool calls under the engine's
/// permission policy, and keeps every step in `request.messages` even on failure.
pub fn run_hooked(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_rounds: usize,
    external: Option<&dyn ExternalTools>,
    mut hooks: LoopHooks<'_>,
) -> Result<ToolLoopResult> {
    let cancel = hooks.cancel;
    let is_cancelled =
        || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
    let mut definitions = engine.available_definitions();
    let external_names: std::collections::HashSet<String> = match external {
        Some(client) => {
            let mut names: std::collections::HashSet<_> =
                definitions.iter().map(|d| d.name.clone()).collect();
            let mut external_names = std::collections::HashSet::new();
            for definition in client.definitions() {
                // A clashing external tool is left out rather than failing the whole turn.
                if names.insert(definition.name.clone()) {
                    external_names.insert(definition.name.clone());
                    definitions.push(definition);
                }
            }
            external_names
        }
        None => Default::default(),
    };
    let fixed_tokens = context::estimate_fixed(request.system_prompt.as_deref(), &definitions);
    let mut usage = TokenUsage::default();
    for _ in 0..max_rounds {
        if is_cancelled() {
            return Err(MehError::Interrupted);
        }
        if let Some(window) = hooks.context_window {
            let budget = context::message_budget(window, fixed_tokens);
            if context::compact(&mut request.messages, budget) {
                (hooks.on_status)("Compacted older conversation to fit the context window");
            }
        }
        (hooks.on_status)("Thinking…");
        let mut overflow_retries = 0;
        let response = loop {
            let mut streamed_any = false;
            let attempt = {
                let LoopHooks {
                    on_text,
                    on_reasoning,
                    on_status,
                    ..
                } = &mut hooks;
                adapter.complete_conversation_streamed(
                    request.clone(),
                    &definitions,
                    &mut |delta| {
                        if is_cancelled() {
                            return;
                        }
                        match delta {
                            StreamDelta::Text(text) => {
                                if !streamed_any {
                                    streamed_any = true;
                                    on_status("Responding…");
                                }
                                on_text(text);
                            }
                            StreamDelta::Reasoning(text) => on_reasoning(text),
                        }
                    },
                )
            };
            match attempt {
                Err(MehError::ProviderUnavailable { ref message, .. })
                    if !streamed_any
                        && overflow_retries < OVERFLOW_RETRIES
                        && context::is_context_overflow(message) =>
                {
                    overflow_retries += 1;
                    let target = context::estimate_messages(&request.messages) / 2;
                    if !context::compact(&mut request.messages, target) {
                        break attempt?;
                    }
                    (hooks.on_status)("Context window exceeded; compacted and retrying…");
                }
                other => break other?,
            }
        };
        if is_cancelled() {
            return Err(MehError::Interrupted);
        }
        usage.add_assign(&response.usage);
        let reported = response.usage.input_tokens + response.usage.output_tokens;
        let estimated = (fixed_tokens + context::estimate_messages(&request.messages)) as u64
            + context::estimate_text(&response.text) as u64;
        let context_tokens = reported.max(estimated);
        let started: Vec<ToolCall> = response.tool_calls.clone();
        let mut calls = response.tool_calls;
        let parsed: Vec<_> = calls.iter_mut().map(parse_arguments).collect();
        request.messages.push(ConversationMessage::Assistant {
            text: response.text.clone(),
            tool_calls: calls.clone(),
            provider_items: response.provider_items,
        });
        if calls.is_empty() {
            return Ok(ToolLoopResult {
                text: response.text,
                usage,
                messages: request.messages.clone(),
                context_tokens,
            });
        }
        for ((call, raw), args) in calls.into_iter().zip(&started).zip(parsed) {
            if is_cancelled() {
                return Err(MehError::Interrupted);
            }
            (hooks.on_status)(&format!("Running tool: {}", call.name));
            (hooks.on_tool_start)(raw);
            let result = args.and_then(|args| {
                if call.name == "request_secret" && !external_names.contains(&call.name) {
                    handle_request_secret(&args, engine, &mut *hooks.on_secret)
                } else if let Some(decision) = engine.effective_decision(&call.name, &args) {
                    let read_shell = call.name == "manage_shell"
                        && matches!(
                            args.get("action").and_then(|v| v.as_str()),
                            Some("list" | "status")
                        );
                    let mut display_call = call.clone();
                    if call.name == "remote_exec" {
                        if let Some(remote) = args
                            .get("remote_id")
                            .and_then(|v| v.as_str())
                            .and_then(|id| engine.remote(id))
                        {
                            display_call.name = crate::remote::remote_approval_preview(
                                remote,
                                args.get("command").and_then(|v| v.as_str()).unwrap_or(""),
                            );
                        }
                    }
                    let approved = decision == PermissionDecision::Ask
                        && !read_shell
                        && (hooks.approve)(&display_call, &args);
                    if is_cancelled() {
                        return Err("interrupted by user".into());
                    }
                    engine
                        .execute(&call.name, &args, approved)
                        .map_err(|e| e.to_string())
                } else if let Some(client) =
                    external.filter(|_| external_names.contains(&call.name))
                {
                    let allowed = match engine.external_decision() {
                        PermissionDecision::Allow => true,
                        PermissionDecision::Ask if client.is_trusted(&call.name) => true,
                        PermissionDecision::Ask => {
                            let mut display_call = call.clone();
                            if let Some(definition) = definitions
                                .iter()
                                .find(|definition| definition.name == call.name)
                            {
                                display_call.name =
                                    format!("{} ({})", definition.description, call.name);
                            }
                            (hooks.approve)(&display_call, &args)
                        }
                        PermissionDecision::Deny => false,
                    };
                    if is_cancelled() {
                        return Err("interrupted by user".into());
                    }
                    if allowed {
                        client.call_cancellable(&call.name, args, cancel)
                    } else {
                        Err("external tool operation not permitted".into())
                    }
                } else {
                    Err(format!("unknown tool '{}'", call.name))
                }
            });
            let (content, is_error) = match result {
                Ok(value) => (value, false),
                Err(error) => (error, true),
            };
            (hooks.on_tool_end)(raw, &content, is_error);
            request.messages.push(ConversationMessage::ToolResult {
                tool_call_id: call.id,
                content,
                is_error,
            });
        }
    }
    Err(MehError::ProviderUnavailable {
        provider: adapter.id().into(),
        message: format!(
            "stopped after {max_rounds} tool rounds without a final answer; send a message to continue"
        ),
    })
}

fn handle_request_secret(
    args: &serde_json::Value,
    engine: &mut ToolEngine,
    on_secret: &mut dyn FnMut(&SecretPromptRequest) -> SecretGrant,
) -> std::result::Result<String, String> {
    let name = args
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| validate_secret_name(s))
        .ok_or_else(|| {
            "invalid or missing secret `name` (use ASCII letters, digits, _ or -)".to_string()
        })?;
    let prompt = args
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `prompt` explaining why the secret is needed".to_string())?;
    let delivery = match args.get("delivery").and_then(serde_json::Value::as_str) {
        Some(raw) => SecretDelivery::parse(raw)
            .ok_or_else(|| "invalid `delivery` (expected `env` or `file`)".to_string())?,
        None => SecretDelivery::Env,
    };
    let suggested_scope = match args.get("scope").and_then(serde_json::Value::as_str) {
        Some(raw) => SecretScope::parse(raw).ok_or_else(|| {
            "invalid `scope` (expected `once`, `session`, or `persistent`)".to_string()
        })?,
        None => SecretScope::Once,
    };
    let req = SecretPromptRequest {
        name: name.to_string(),
        prompt: prompt.to_string(),
        suggested_scope,
        delivery,
        has_stored_persistent: engine.secrets().has_persistent(name),
    };
    let meta = match on_secret(&req) {
        SecretGrant::Declined => return Err("Secret request was declined by user.".into()),
        SecretGrant::UseStored { delivery } => engine
            .secrets_mut()
            .activate_persistent(name, delivery, prompt)
            .map_err(|e| e.to_string())?,
        SecretGrant::Provided {
            value,
            scope,
            delivery,
        } => engine
            .secrets_mut()
            .store(name, value.as_str(), scope, delivery, prompt)
            .map_err(|e| e.to_string())?,
    };
    let usage_hint = match meta.delivery {
        SecretDelivery::Env => format!(
            "Injected into shell commands as ${}. The value is never shown to the assistant.",
            meta.env_var
        ),
        SecretDelivery::File => format!(
            "Written to a private 0600 temp file at ${} for shell commands (e.g. `sudo -S -p '' <cmd> < \"${}\"`).",
            meta.env_var, meta.env_var
        ),
    };
    Ok(serde_json::json!({
        "status": "granted",
        "name": meta.name,
        "scope": meta.scope.short_label(),
        "delivery": meta.delivery.label(),
        "env_var": meta.env_var,
        "usage_hint": usage_hint,
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PermissionMode;
    use meh_core::{AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus};
    struct Mock(ProviderConfig);
    impl ProviderAdapter for Mock {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            _: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            let (text, calls) = if req.messages.len() == 1 {
                (
                    "",
                    vec![ToolCall {
                        id: "call".into(),
                        name: "write_file".into(),
                        arguments: r#"{"path":"a","content":"value"}"#.into(),
                    }],
                )
            } else {
                assert!(
                    matches!(&req.messages[1], ConversationMessage::Assistant { provider_items, .. } if provider_items[0]["encrypted_content"] == "ciphertext")
                );
                assert!(matches!(
                    req.messages.last(),
                    Some(ConversationMessage::ToolResult {
                        is_error: false,
                        ..
                    })
                ));
                ("done", vec![])
            };
            Ok(meh_providers::CompletionResponse {
                text: text.into(),
                usage: TokenUsage::default(),
                provider_items: if calls.is_empty() {
                    vec![]
                } else {
                    vec![
                        serde_json::json!({"type":"reasoning", "encrypted_content":"ciphertext"}),
                        serde_json::json!({"type":"function_call", "call_id":"call"}),
                    ]
                },
                tool_calls: calls,
            })
        }
    }
    #[test]
    fn tool_result_returns_to_provider_and_permissions_are_requested() {
        let root = std::env::temp_dir().join(format!("meh-loop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::new(&root, PermissionMode::Ask).unwrap();
        let config = ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        let mut request = ConversationRequest {
            model: "model".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User {
                text: "write".into(),
            }],
        };
        let mut approvals = 0;
        let mut deltas = Vec::new();
        let result = run_with_external_streamed(
            &Mock(config),
            &mut request,
            &mut engine,
            2,
            |_, _| {
                approvals += 1;
                true
            },
            None,
            &mut |delta| deltas.push(delta.to_owned()),
        )
        .unwrap();
        assert_eq!(result.text, "done");
        assert_eq!(deltas, ["done"]);
        assert_eq!(approvals, 1);
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"value");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn request_secret_injects_into_shell_redacts_output_and_expires_once() {
        use crate::secrets::SecretGrant;
        use meh_core::{SecretDelivery, SecretScope};
        struct SecretFlowMock(ProviderConfig);
        impl ProviderAdapter for SecretFlowMock {
            fn config(&self) -> &ProviderConfig {
                &self.0
            }
            fn health_check(&self) -> Result<ProviderStatus> {
                Ok(ProviderStatus::Ready)
            }
            fn list_models(&self) -> Result<Vec<ModelInfo>> {
                Ok(vec![])
            }
            fn complete(
                &self,
                _: meh_providers::CompletionRequest,
            ) -> Result<meh_providers::CompletionResponse> {
                unreachable!()
            }
            fn complete_conversation(
                &self,
                req: ConversationRequest,
                _: &[meh_providers::ToolDefinition],
            ) -> Result<meh_providers::CompletionResponse> {
                let calls = match req.messages.len() {
                    1 => vec![ToolCall {
                        id: "c1".into(),
                        name: "request_secret".into(),
                        arguments: r#"{"name":"sudo_password","prompt":"Need sudo","delivery":"file","scope":"once"}"#.into(),
                    }],
                    3 => vec![ToolCall {
                        id: "c2".into(),
                        name: "shell".into(),
                        arguments: r#"{"command":"cat \"$MEH_SECRET_FILE_SUDO_PASSWORD\""}"#.into(),
                    }],
                    5 => vec![ToolCall {
                        id: "c3".into(),
                        name: "shell".into(),
                        arguments: r#"{"command":"printf '%s' \"${MEH_SECRET_FILE_SUDO_PASSWORD:-UNSET}\""}"#.into(),
                    }],
                    _ => vec![],
                };
                Ok(meh_providers::CompletionResponse {
                    text: if calls.is_empty() {
                        "done".into()
                    } else {
                        String::new()
                    },
                    usage: TokenUsage::default(),
                    provider_items: vec![],
                    tool_calls: calls,
                })
            }
        }

        let root = std::env::temp_dir().join(format!("meh-secret-loop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let config = ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        let mut engine = ToolEngine::new(&root, crate::PermissionMode::FullAccess).unwrap();
        let mut request = ConversationRequest {
            model: "m".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User {
                text: "run sudo".into(),
            }],
        };
        let result = run_with_external_streamed_and_secrets(
            &SecretFlowMock(config),
            &mut request,
            &mut engine,
            6,
            |_, _| true,
            None,
            &mut |_| {},
            &mut |req| {
                assert_eq!(req.name, "sudo_password");
                assert_eq!(req.delivery, SecretDelivery::File);
                SecretGrant::Provided {
                    value: zeroize::Zeroizing::new("hunter2-secret".into()),
                    scope: SecretScope::Once,
                    delivery: SecretDelivery::File,
                }
            },
        )
        .unwrap();
        assert_eq!(result.text, "done");
        let serialized = format!("{:?}", result.messages);
        assert!(
            !serialized.contains("hunter2-secret"),
            "secret leaked into LLM transcript: {serialized}"
        );
        assert!(serialized.contains("MEH_SECRET_FILE_SUDO_PASSWORD"));
        assert!(serialized.contains("[REDACTED]"));
        assert!(serialized.contains("UNSET"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_flag_interrupts_tool_loop() {
        let root = std::env::temp_dir().join(format!("meh-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::new(&root, PermissionMode::FullAccess).unwrap();
        let config = ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        let mut request = ConversationRequest {
            model: "model".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User {
                text: "write".into(),
            }],
        };
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let err = match run_hooked(
            &Mock(config),
            &mut request,
            &mut engine,
            2,
            None,
            LoopHooks {
                approve: Box::new(|_, _| true),
                cancel: Some(&cancel),
                ..LoopHooks::default()
            },
        ) {
            Err(err) => err,
            Ok(_) => panic!("expected Interrupted error"),
        };
        assert!(matches!(err, MehError::Interrupted), "got {err:?}");
        assert!(!root.join("a").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    use meh_core::{AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus};
    struct FailAfterWrite(ProviderConfig);
    impl ProviderAdapter for FailAfterWrite {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            _: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            if req.messages.len() > 1 {
                return Err(MehError::Config("later failure".into()));
            }
            Ok(meh_providers::CompletionResponse {
                text: String::new(),
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls: vec![ToolCall {
                    id: "id".into(),
                    name: "write_file".into(),
                    arguments: r#"{"path":"a","content":"value"}"#.into(),
                }],
            })
        }
    }
    #[test]
    fn preserves_side_effect_and_tool_result_on_later_failure() {
        let root = std::env::temp_dir().join(format!("meh-loop-failure-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::new(&root, crate::PermissionMode::Ask).unwrap();
        let cfg = ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        let mut request = ConversationRequest {
            model: "model".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User {
                text: "write".into(),
            }],
        };
        assert!(run_with_transcript(
            &FailAfterWrite(cfg),
            &mut request,
            &mut engine,
            2,
            |_, _| true
        )
        .is_err());
        assert!(matches!(
            request.messages.last(),
            Some(ConversationMessage::ToolResult {
                is_error: false,
                ..
            })
        ));
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"value");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod external_tests {
    use super::*;
    use meh_core::{AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct MockProvider(ProviderConfig);
    impl ProviderAdapter for MockProvider {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            definitions: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            assert!(definitions.iter().any(|d| d.name == "mcp_0_0"));
            let calls = if req.messages.len() == 1 {
                vec![ToolCall {
                    id: "id".into(),
                    name: "mcp_0_0".into(),
                    arguments: r#"{"x":1}"#.into(),
                }]
            } else {
                vec![]
            };
            Ok(meh_providers::CompletionResponse {
                text: "done".into(),
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls: calls,
            })
        }
    }
    struct MockMcp(AtomicUsize);
    impl ExternalTools for MockMcp {
        fn definitions(&self) -> Vec<meh_providers::ToolDefinition> {
            vec![meh_providers::ToolDefinition {
                name: "mcp_0_0".into(),
                description: "test".into(),
                input_schema: serde_json::json!({"type":"object"}),
            }]
        }
        fn call(&self, _: &str, args: serde_json::Value) -> std::result::Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(args.to_string())
        }
    }
    #[test]
    fn external_calls_require_approval_and_return_results() {
        let root = std::env::temp_dir().join(format!("meh-external-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let config = ProviderConfig {
            id: "test".into(),
            display_name: "test".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        let client = MockMcp(AtomicUsize::new(0));
        for (policy, answer, expected) in [
            (crate::PermissionPolicy::read_only_plan(), true, false),
            (
                crate::PermissionPolicy::from_mode(crate::PermissionMode::Ask),
                false,
                false,
            ),
            (
                crate::PermissionPolicy::from_mode(crate::PermissionMode::Ask),
                true,
                true,
            ),
            (
                crate::PermissionPolicy::from_mode(crate::PermissionMode::FullAccess),
                false,
                true,
            ),
        ] {
            let before = client.0.load(Ordering::SeqCst);
            let mut request = ConversationRequest {
                model: "m".into(),
                system_prompt: None,
                messages: vec![ConversationMessage::User { text: "run".into() }],
            };
            let mut engine = ToolEngine::with_policy(&root, &[], policy).unwrap();
            let result = run_with_external(
                &MockProvider(config.clone()),
                &mut request,
                &mut engine,
                2,
                |call, _| {
                    assert!(call.name.contains("mcp_0_0"));
                    answer
                },
                Some(&client),
            )
            .unwrap();
            assert!(
                matches!(&result.messages[2], ConversationMessage::ToolResult { is_error, .. } if *is_error != expected)
            );
            assert_eq!(
                client.0.load(Ordering::SeqCst),
                before + usize::from(expected)
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    struct SearchingProvider(ProviderConfig);
    impl ProviderAdapter for SearchingProvider {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            tools: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            assert!(tools.iter().any(|t| t.name == "web_search"));
            let (text, tool_calls) = match req.messages.last() {
                Some(ConversationMessage::ToolResult {
                    content, is_error, ..
                }) => {
                    assert!(!is_error, "{content}");
                    assert!(content.contains("https://docs.rs/"), "{content}");
                    ("found it".to_string(), vec![])
                }
                _ => (
                    String::new(),
                    vec![ToolCall {
                        id: "ws".into(),
                        name: "web_search".into(),
                        arguments: r#"{"query":"docs","max_results":1}"#.into(),
                    }],
                ),
            };
            Ok(meh_providers::CompletionResponse {
                text,
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls,
            })
        }
    }

    #[test]
    fn web_search_tool_result_returns_to_provider_without_prompt_in_ask_mode() {
        let (url, server) = crate::tools::tests::one_shot_http(
            r#"{"results":[{"title":"Docs","url":"https://docs.rs/","content":"Rust docs"}]}"#,
        );
        let root = std::env::temp_dir().join(format!("meh-loop-ws-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::new(&root, crate::PermissionMode::Ask).unwrap();
        engine.set_web_search_config(meh_config::WebSearchConfig {
            rustxng_url: url,
            ..Default::default()
        });
        let mut request = ConversationRequest {
            model: "model".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User {
                text: "search".into(),
            }],
        };
        let config = ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        let mut prompts = 0;
        let result = run(
            &SearchingProvider(config),
            request.clone(),
            &mut engine,
            3,
            |_, _| {
                prompts += 1;
                false
            },
        )
        .unwrap();
        request.messages.clear();
        assert_eq!(result.text, "found it");
        assert_eq!(prompts, 0, "read-access web_search is allowed in Ask mode");
        assert!(server.join().unwrap().contains("max_results=1"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Calls `update_ui_style` once, then echoes the tool result back as its final text.
    struct StyleProvider(ProviderConfig);
    impl ProviderAdapter for StyleProvider {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            tools: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            assert!(tools.iter().any(|t| t.name == "update_ui_style"));
            let (text, tool_calls) = match req.messages.last() {
                Some(ConversationMessage::ToolResult { content, .. }) => (content.clone(), vec![]),
                _ => (
                    String::new(),
                    vec![ToolCall {
                        id: "style".into(),
                        name: "update_ui_style".into(),
                        arguments: r#"{"border_style":"double"}"#.into(),
                    }],
                ),
            };
            Ok(meh_providers::CompletionResponse {
                text,
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls,
            })
        }
    }

    fn style_provider() -> StyleProvider {
        StyleProvider(ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        })
    }

    fn style_request() -> ConversationRequest {
        ConversationRequest {
            model: "model".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User {
                text: "use a double border".into(),
            }],
        }
    }

    #[test]
    fn ui_style_tool_applies_theme_without_prompt_in_ask_mode() {
        let root = std::env::temp_dir().join(format!("meh-loop-style-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let sink = std::sync::Arc::new(crate::ui_style::MemoryUiStyleSink::new(
            meh_core::ThemeConfig::default(),
        ));
        let mut engine = ToolEngine::new(&root, crate::PermissionMode::Ask).unwrap();
        engine.set_ui_style_sink(sink.clone());
        let mut prompts = 0;
        let result = run(
            &style_provider(),
            style_request(),
            &mut engine,
            3,
            |_, _| {
                prompts += 1;
                false
            },
        )
        .unwrap();
        assert_eq!(prompts, 0, "read-access update_ui_style needs no approval");
        assert_eq!(
            result.text,
            "Updated UI style: border_style: rounded → double. Preset: Sakura Blush."
        );
        let applied = sink.applied();
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0].border_style, meh_core::BorderStyle::Double);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ui_style_tool_with_deny_override_never_reaches_sink() {
        let root = std::env::temp_dir().join(format!("meh-loop-style-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let sink = std::sync::Arc::new(crate::ui_style::MemoryUiStyleSink::new(
            meh_core::ThemeConfig::default(),
        ));
        let mut policy = crate::PermissionPolicy::from_mode(crate::PermissionMode::Ask);
        policy.set_override_for_key("update_ui_style", crate::ToolPermissionOverride::Deny);
        let mut engine = ToolEngine::with_policy(&root, &[], policy).unwrap();
        engine.set_ui_style_sink(sink.clone());
        let mut prompts = 0;
        let result = run(
            &style_provider(),
            style_request(),
            &mut engine,
            3,
            |_, _| {
                prompts += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(prompts, 0, "Deny never asks for approval");
        assert_eq!(result.text, "tool operation not permitted");
        assert!(sink.applied().is_empty());
        assert!(matches!(
            &result.messages[2],
            ConversationMessage::ToolResult { is_error: true, .. }
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Calls `remote_exec` once, then echoes the tool result back as its final text.
    struct RemoteProvider(ProviderConfig);
    impl ProviderAdapter for RemoteProvider {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            tools: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            assert!(tools.iter().any(|t| t.name == "remote_exec"));
            assert!(tools.iter().any(|t| t.name == "remote_list"));
            let (text, tool_calls) = match req.messages.last() {
                Some(ConversationMessage::ToolResult { content, .. }) => (content.clone(), vec![]),
                _ => (
                    String::new(),
                    vec![ToolCall {
                        id: "remote".into(),
                        name: "remote_exec".into(),
                        arguments: r#"{"remote_id":"prod","command":"uptime"}"#.into(),
                    }],
                ),
            };
            Ok(meh_providers::CompletionResponse {
                text,
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls,
            })
        }
    }

    fn remote_engine(
        policy: crate::PermissionPolicy,
        mode: meh_core::RemoteAccessMode,
    ) -> (ToolEngine, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("meh-loop-remote-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::with_policy(&root, &[], policy).unwrap();
        let mut remote = meh_core::RemoteHostConfig::new("prod", "deploy", "example.com");
        remote.access_mode = mode;
        engine.set_remotes(vec![remote]);
        (engine, root)
    }

    #[test]
    fn ask_remote_prompts_with_preview_even_under_full_access_and_rejection_never_runs() {
        let (mut engine, root) = remote_engine(
            crate::PermissionPolicy::from_mode(crate::PermissionMode::FullAccess),
            meh_core::RemoteAccessMode::Ask,
        );
        let mut prompts = Vec::new();
        let result = run(
            &RemoteProvider(style_provider().0),
            style_request(),
            &mut engine,
            3,
            |call, _| {
                prompts.push(call.name.clone());
                false
            },
        )
        .unwrap();
        assert_eq!(
            prompts,
            ["[REMOTE deploy@example.com:22 (Ask)] $ uptime".to_string()]
        );
        assert!(result.text.contains("not permitted"), "{}", result.text);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn denied_remote_exec_never_prompts() {
        let mut policy = crate::PermissionPolicy::from_mode(crate::PermissionMode::FullAccess);
        policy.set_override_for_key("remote_exec", meh_core::ToolPermissionOverride::Deny);
        let (mut engine, root) = remote_engine(policy, meh_core::RemoteAccessMode::Allow);
        let mut prompts = 0;
        let result = run(
            &RemoteProvider(style_provider().0),
            style_request(),
            &mut engine,
            3,
            |_, _| {
                prompts += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(prompts, 0);
        assert!(result.text.contains("not permitted"), "{}", result.text);
        let (mut engine, root2) = remote_engine(
            crate::PermissionPolicy::read_only_plan(),
            meh_core::RemoteAccessMode::Allow,
        );
        let result = run(
            &RemoteProvider(style_provider().0),
            style_request(),
            &mut engine,
            3,
            |_, _| {
                prompts += 1;
                true
            },
        )
        .unwrap();
        assert_eq!(prompts, 0, "plan mode denies remote_exec without asking");
        assert!(result.text.contains("not permitted"), "{}", result.text);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(root2).unwrap();
    }
}

#[cfg(test)]
mod argument_tests {
    use super::*;
    use crate::PermissionMode;
    use meh_core::{AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus};

    /// Sends one malformed tool call, then answers once it sees the tool error.
    struct Malformed(ProviderConfig);
    impl ProviderAdapter for Malformed {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation_streamed(
            &self,
            req: ConversationRequest,
            _: &[meh_providers::ToolDefinition],
            on_delta: &mut dyn FnMut(StreamDelta<'_>),
        ) -> Result<meh_providers::CompletionResponse> {
            on_delta(StreamDelta::Reasoning("hmm"));
            let tool_calls = if req.messages.len() == 1 {
                vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: "{\"path\": ".into(),
                }]
            } else {
                vec![]
            };
            Ok(meh_providers::CompletionResponse {
                text: if tool_calls.is_empty() { "done" } else { "" }.into(),
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls,
            })
        }
    }

    /// Rejects requests whose history is longer than `limit` messages as too long.
    struct SmallContext(ProviderConfig, usize, std::sync::atomic::AtomicUsize);
    impl ProviderAdapter for SmallContext {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(
            &self,
            _: meh_providers::CompletionRequest,
        ) -> Result<meh_providers::CompletionResponse> {
            unreachable!()
        }
        fn complete_conversation(
            &self,
            req: ConversationRequest,
            _: &[meh_providers::ToolDefinition],
        ) -> Result<meh_providers::CompletionResponse> {
            self.2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if req.messages.len() > self.1 {
                return Err(MehError::ProviderUnavailable {
                    provider: "mock".into(),
                    message: "HTTP 400: maximum context length exceeded".into(),
                });
            }
            Ok(meh_providers::CompletionResponse {
                text: "fits".into(),
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls: vec![],
            })
        }
    }

    #[test]
    fn context_overflow_is_compacted_and_retried() {
        let root = tempfile::tempdir().unwrap();
        let mut engine = ToolEngine::new(root.path(), PermissionMode::FullAccess).unwrap();
        let mut messages = Vec::new();
        for n in 0..6 {
            messages.push(ConversationMessage::User {
                text: format!("old request {n} {}", "z".repeat(2_000)),
            });
            messages.push(ConversationMessage::Assistant {
                text: "ok".into(),
                tool_calls: vec![],
                provider_items: vec![],
            });
        }
        messages.push(ConversationMessage::User { text: "now".into() });
        let adapter = SmallContext(
            ProviderConfig {
                id: "mock".into(),
                display_name: "mock".into(),
                kind: ProviderKind::OpenAiCompat,
                enabled: true,
                base_url: None,
                default_model: None,
                command: None,
                args: vec![],
                auth_method: AuthMethod::None,
                reset_ticket_supported: false,
            },
            4,
            std::sync::atomic::AtomicUsize::new(0),
        );
        let mut request = ConversationRequest {
            model: "m".into(),
            system_prompt: None,
            messages,
        };
        let result = run_hooked(
            &adapter,
            &mut request,
            &mut engine,
            DEFAULT_MAX_ROUNDS,
            None,
            LoopHooks::default(),
        )
        .unwrap();
        assert_eq!(result.text, "fits");
        assert!(adapter.2.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        let ConversationMessage::User { text } = &request.messages[0] else {
            panic!()
        };
        assert!(text.starts_with(crate::context::DROPPED_NOTE));
        assert!(result.context_tokens > 0);
    }

    #[test]
    fn malformed_arguments_become_a_tool_error_without_poisoning_history() {
        let root = tempfile::tempdir().unwrap();
        let mut engine = ToolEngine::new(root.path(), PermissionMode::FullAccess).unwrap();
        let adapter = Malformed(ProviderConfig {
            id: "mock".into(),
            display_name: "mock".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        });
        let mut request = ConversationRequest {
            model: "m".into(),
            system_prompt: None,
            messages: vec![ConversationMessage::User { text: "go".into() }],
        };
        let events = std::cell::RefCell::new(Vec::new());
        let result = run_hooked(
            &adapter,
            &mut request,
            &mut engine,
            DEFAULT_MAX_ROUNDS,
            None,
            LoopHooks {
                on_reasoning: Box::new(|t| events.borrow_mut().push(format!("think:{t}"))),
                on_tool_start: Box::new(|c| {
                    events.borrow_mut().push(format!("start:{}", c.arguments))
                }),
                on_tool_end: Box::new(|c, _, err| {
                    events.borrow_mut().push(format!("end:{}:{err}", c.id))
                }),
                ..LoopHooks::default()
            },
        )
        .unwrap();
        assert_eq!(result.text, "done");
        assert!(matches!(
            &request.messages[1],
            ConversationMessage::Assistant { tool_calls, .. } if tool_calls[0].arguments == "{}"
        ));
        assert!(matches!(
            &request.messages[2],
            ConversationMessage::ToolResult { is_error: true, content, .. }
                if content.contains("not valid JSON") && content.contains("{\"path\": ")
        ));
        assert_eq!(
            events.into_inner(),
            ["think:hmm", "start:{\"path\": ", "end:c1:true", "think:hmm"]
        );
    }
}
