//! Bounded structured tool-call loop; the host owns approval decisions.
use crate::tools::{definitions, PermissionDecision, ToolEngine};
use meh_core::{MehError, Result, TokenUsage};
use meh_providers::{ConversationMessage, ConversationRequest, ProviderAdapter, ToolCall};

/// External tool client retained for the duration of a conversation.
pub trait ExternalTools {
    fn definitions(&self) -> Vec<meh_providers::ToolDefinition>;
    fn call(&self, name: &str, arguments: serde_json::Value)
        -> std::result::Result<String, String>;
}

pub struct ToolLoopResult {
    pub text: String,
    pub usage: TokenUsage,
    pub messages: Vec<ConversationMessage>,
}

pub fn run(
    adapter: &dyn ProviderAdapter,
    mut request: ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    mut approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
) -> Result<ToolLoopResult> {
    run_with_transcript(adapter, &mut request, engine, max_turns, &mut approve)
}

/// Preserve the conversation even if a later provider call or turn limit fails.
pub fn run_with_transcript(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    mut approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
) -> Result<ToolLoopResult> {
    run_with_external(adapter, request, engine, max_turns, &mut approve, None)
}

pub fn run_with_external(
    adapter: &dyn ProviderAdapter,
    request: &mut ConversationRequest,
    engine: &mut ToolEngine,
    max_turns: usize,
    mut approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
    external: Option<&dyn ExternalTools>,
) -> Result<ToolLoopResult> {
    run_with_external_streamed(
        adapter,
        request,
        engine,
        max_turns,
        &mut approve,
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
    mut approve: impl FnMut(&ToolCall, &serde_json::Value) -> bool,
    external: Option<&dyn ExternalTools>,
    on_text: &mut dyn FnMut(&str),
) -> Result<ToolLoopResult> {
    let mut definitions = definitions();
    if let Some(client) = external {
        let mut names: std::collections::HashSet<_> =
            definitions.iter().map(|d| d.name.clone()).collect();
        for definition in client.definitions() {
            if !names.insert(definition.name.clone()) {
                return Err(MehError::Config("duplicate tool name".into()));
            }
            definitions.push(definition);
        }
    }
    let mut usage = TokenUsage::default();
    for _ in 0..max_turns {
        let response =
            adapter.complete_conversation_streamed(request.clone(), &definitions, on_text)?;
        usage.add_assign(&response.usage);
        if response.provider_items.is_empty() {
            request.messages.push(ConversationMessage::Assistant {
                text: response.text.clone(),
                tool_calls: response.tool_calls.clone(),
            });
        } else {
            request.messages.push(ConversationMessage::ProviderItems {
                items: response.provider_items.clone(),
            });
        }
        if response.tool_calls.is_empty() {
            return Ok(ToolLoopResult {
                text: response.text,
                usage,
                messages: request.messages.clone(),
            });
        }
        for call in response.tool_calls {
            let result = serde_json::from_str::<serde_json::Value>(&call.arguments)
                .map_err(|e| format!("invalid tool arguments: {e}"))
                .and_then(|args| {
                    if let Some(decision) = engine.decision_for(&call.name) {
                        let approved = decision == PermissionDecision::Ask && approve(&call, &args);
                        engine
                            .execute(&call.name, &args, approved)
                            .map_err(|e| e.to_string())
                    } else if let Some(client) =
                        external.filter(|c| c.definitions().iter().any(|d| d.name == call.name))
                    {
                        let allowed = match engine.external_decision() {
                            PermissionDecision::Allow => true,
                            PermissionDecision::Ask => {
                                let mut display_call = call.clone();
                                if let Some(definition) = definitions
                                    .iter()
                                    .find(|definition| definition.name == call.name)
                                {
                                    display_call.name =
                                        format!("{} ({})", definition.description, call.name);
                                }
                                approve(&display_call, &args)
                            }
                            PermissionDecision::Deny => false,
                        };
                        if allowed {
                            client.call(&call.name, args)
                        } else {
                            Err("external tool operation not permitted".into())
                        }
                    } else {
                        Err("unknown tool".into())
                    }
                });
            let (content, is_error) = match result {
                Ok(value) => (value, false),
                Err(error) => (error, true),
            };
            request.messages.push(ConversationMessage::ToolResult {
                tool_call_id: call.id,
                content,
                is_error,
            });
        }
    }
    Err(MehError::ProviderUnavailable {
        provider: adapter.id().into(),
        message: "tool turn limit reached".into(),
    })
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
                    matches!(&req.messages[1], ConversationMessage::ProviderItems { items } if items[0]["encrypted_content"] == "ciphertext")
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
        for (mode, answer, expected) in [
            (crate::PermissionMode::Plan, true, false),
            (crate::PermissionMode::Ask, false, false),
            (crate::PermissionMode::Ask, true, true),
            (crate::PermissionMode::FullAuto, false, true),
        ] {
            let before = client.0.load(Ordering::SeqCst);
            let mut request = ConversationRequest {
                model: "m".into(),
                system_prompt: None,
                messages: vec![ConversationMessage::User { text: "run".into() }],
            };
            let mut engine = ToolEngine::new(&root, mode).unwrap();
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
}
