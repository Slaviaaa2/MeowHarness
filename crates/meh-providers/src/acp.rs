//! Adapter for external ACP agents. Permissions are delegated to the host.
use crate::{CompletionRequest, CompletionResponse, ProviderAdapter};
use meh_core::{MehError, ModelInfo, ProviderConfig, ProviderStatus, Result, TokenUsage};
use meh_protocol::{
    acp::{self, ClientEvents},
    acp_sdk::{
        self as sdk,
        v1::schema::{
            ContentBlock, NewSessionRequest, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, SessionNotification, SessionUpdate, TextContent,
        },
    },
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

/// The embedding application decides whether ACP permission requests are allowed.
pub trait PermissionHandler: Send + Sync + 'static {
    fn decide(&self, request: RequestPermissionRequest) -> RequestPermissionResponse;
}
/// Safe default for applications that have no approval UI.
pub struct DenyPermissions;
impl PermissionHandler for DenyPermissions {
    fn decide(&self, _: RequestPermissionRequest) -> RequestPermissionResponse {
        RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
    }
}
struct Events {
    text: Mutex<String>,
    permissions: Arc<dyn PermissionHandler>,
    ready: Arc<AtomicBool>,
}
impl ClientEvents for Events {
    fn session_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }
    fn update(&self, notification: SessionNotification) {
        if let SessionUpdate::AgentMessageChunk(chunk) = notification.update {
            if let ContentBlock::Text(text) = chunk.content {
                self.text.lock().unwrap().push_str(&text.text);
            }
        }
    }
    fn permission(&self, request: RequestPermissionRequest) -> RequestPermissionResponse {
        self.permissions.decide(request)
    }
}
struct Turn {
    prompt: String,
    answer: mpsc::SyncSender<std::result::Result<String, String>>,
}
/// A persistent ACP session, shared across completion calls.
pub struct AcpAgentAdapter {
    config: ProviderConfig,
    tx: tokio::sync::mpsc::UnboundedSender<Turn>,
    ready: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
}
impl AcpAgentAdapter {
    /// Start the ACP process on a dedicated runtime. MCP servers are attached at session creation.
    pub fn new(
        config: ProviderConfig,
        cwd: PathBuf,
        mcp_servers: Vec<sdk::v1::schema::McpServer>,
        permissions: Arc<dyn PermissionHandler>,
    ) -> Result<Self> {
        Self::new_with_additional_roots(config, cwd, Vec::new(), mcp_servers, permissions)
    }
    pub fn new_with_additional_roots(
        config: ProviderConfig,
        cwd: PathBuf,
        additional_roots: Vec<PathBuf>,
        mcp_servers: Vec<sdk::v1::schema::McpServer>,
        permissions: Arc<dyn PermissionHandler>,
    ) -> Result<Self> {
        let command = config
            .command
            .clone()
            .ok_or_else(|| MehError::Config("ACP provider requires a command".into()))?;
        let args = config.args.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Turn>();
        let ready = Arc::new(AtomicBool::new(false));
        let worker_ready = ready.clone();
        let exited = Arc::new(AtomicBool::new(false));
        let worker_exited = exited.clone();
        thread::Builder::new()
            .name(format!("meh-acp-{}", config.id))
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    worker_exited.store(true, Ordering::Release);
                    return;
                };
                runtime.block_on(async move {
                    let events = Arc::new(Events {
                        text: Mutex::new(String::new()),
                        permissions,
                        ready: worker_ready.clone(),
                    });
                    let (handle, turns) = acp::session_channel(1);
                    let agent = sdk::AcpAgent::new(sdk::AcpAgentConfig::new(command).args(args));
                    let session = NewSessionRequest::new(cwd)
                        .additional_directories(additional_roots)
                        .mcp_servers(mcp_servers);
                    let mut driver =
                        tokio::spawn(acp::drive_session(agent, session, events.clone(), turns));
                    let mut driver_finished = false;
                    loop {
                        let turn = tokio::select! {
                            _ = &mut driver => { driver_finished = true; break; },
                            turn = rx.recv() => match turn { Some(turn) => turn, None => break },
                        };
                        events.text.lock().unwrap().clear();
                        let response = handle
                            .prompt(vec![ContentBlock::Text(TextContent::new(turn.prompt))])
                            .await;
                        let result = response
                            .map_err(|_| "ACP prompt failed or session closed".to_string())
                            .and_then(|response| {
                                if response.stop_reason == sdk::v1::schema::StopReason::Cancelled {
                                    Err("ACP prompt was cancelled".into())
                                } else {
                                    Ok(events.text.lock().unwrap().clone())
                                }
                            });
                        let _ = turn.answer.send(result);
                    }
                    drop(handle);
                    if !driver_finished
                        && tokio::time::timeout(std::time::Duration::from_millis(200), &mut driver)
                            .await
                            .is_err()
                    {
                        driver.abort();
                        let _ = driver.await;
                    }
                    worker_ready.store(false, Ordering::Release);
                });
                worker_exited.store(true, Ordering::Release);
            })
            .map_err(MehError::Io)?;
        Ok(Self {
            config,
            tx,
            ready,
            exited,
        })
    }
    pub fn is_closed(&self) -> bool {
        self.exited.load(Ordering::Acquire) || self.tx.is_closed()
    }
    fn unavailable(&self, message: &str) -> MehError {
        MehError::ProviderUnavailable {
            provider: self.config.id.clone(),
            message: message.into(),
        }
    }
}
impl ProviderAdapter for AcpAgentAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
    fn health_check(&self) -> Result<ProviderStatus> {
        if !self.config.enabled {
            return Ok(ProviderStatus::Disabled);
        }
        if self.is_closed() {
            return Ok(ProviderStatus::Offline {
                reason: "ACP session closed".into(),
            });
        }
        if self.ready.load(Ordering::Acquire) {
            return Ok(ProviderStatus::Ready);
        }
        Ok(ProviderStatus::Offline {
            reason: "ACP availability is verified on the first prompt".into(),
        })
    }
    fn list_models(&self) -> Result<Vec<ModelInfo>> {
        Ok(self
            .config
            .default_model
            .iter()
            .map(|id| ModelInfo {
                id: id.clone(),
                display_name: None,
                context_window: None,
                supports_tools: false,
                supports_vision: false,
                supports_reasoning: false,
            })
            .collect())
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        if !self.config.enabled {
            return Err(self.unavailable("provider disabled"));
        }
        if self
            .config
            .default_model
            .as_ref()
            .is_some_and(|model| !request.model.is_empty() && &request.model != model)
        {
            return Err(self.unavailable("ACP model selection is not supported by this adapter"));
        }
        let prompt = match request.system_prompt {
            Some(system) => format!("{system}\n\n{}", request.prompt),
            None => request.prompt,
        };
        let (answer, receive) = mpsc::sync_channel(1);
        self.tx
            .send(Turn { prompt, answer })
            .map_err(|_| self.unavailable("ACP session closed"))?;
        let text = receive
            .recv()
            .map_err(|_| self.unavailable("ACP session closed"))?
            .map_err(|message| self.unavailable(&message))?;
        Ok(CompletionResponse {
            text,
            usage: TokenUsage::default(),
            provider_items: vec![],
            tool_calls: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdk::v1::schema::{ContentChunk, SessionUpdate};

    #[test]
    fn collects_agent_text_and_marks_ready() {
        let ready = Arc::new(AtomicBool::new(false));
        let events = Events {
            text: Mutex::new(String::new()),
            permissions: Arc::new(DenyPermissions),
            ready: ready.clone(),
        };
        events.session_ready();
        events.update(SessionNotification::new(
            "s",
            SessionUpdate::AgentMessageChunk(ContentChunk::new("hello".into())),
        ));
        events.update(SessionNotification::new(
            "s",
            SessionUpdate::AgentMessageChunk(ContentChunk::new(" world".into())),
        ));
        assert!(ready.load(Ordering::Acquire));
        assert_eq!(*events.text.lock().unwrap(), "hello world");
    }

    #[cfg(unix)]
    #[test]
    fn worker_stops_on_drop_and_detects_exit() {
        fn adapter(command: &str) -> AcpAgentAdapter {
            let config: ProviderConfig = serde_json::from_value(serde_json::json!({
                "id":"acp", "display_name":"ACP", "kind":"acp_agent", "command":command
            }))
            .unwrap();
            AcpAgentAdapter::new(
                config,
                PathBuf::from("/"),
                vec![],
                Arc::new(DenyPermissions),
            )
            .unwrap()
        }
        fn wait_for(mut predicate: impl FnMut() -> bool) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !predicate() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let hanging = adapter("cat");
        let exited = hanging.exited.clone();
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(hanging);
        wait_for(|| exited.load(Ordering::Acquire));
        let immediate = adapter("false");
        wait_for(|| immediate.is_closed());
    }

    #[test]
    fn missing_command_is_rejected() {
        let config: ProviderConfig = serde_json::from_value(
            serde_json::json!({"id":"acp", "display_name":"ACP", "kind":"acp_agent"}),
        )
        .unwrap();
        assert!(AcpAgentAdapter::new(
            config,
            PathBuf::from("/"),
            vec![],
            Arc::new(DenyPermissions)
        )
        .is_err());
    }
}
