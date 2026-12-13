//! ACP v1 stdio bridge; session state and model routing are owned by the host.
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
    NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest,
    PromptResponse, RequestPermissionOutcome, RequestPermissionRequest, SessionConfigOption,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, StopReason, TextContent, ToolCallUpdate,
};
use agent_client_protocol::{Agent, Stdio};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

/// How long a permission request may wait for the client before it is treated as denied.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(300);

/// Host implements session creation and prompt execution, including permissions.
pub trait Backend: Send + Sync + 'static {
    fn new_session(&self, request: NewSessionRequest) -> anyhow::Result<String>;
    /// Run one prompt turn on a blocking worker thread. Output, tool progress and permission
    /// requests go through `turn`; return `Cancelled` once `turn.is_cancelled()` is observed.
    fn prompt(&self, request: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason>;
    /// Return ACP v1 session configuration options (such as the selectable model list) for `session_id`.
    fn session_config_options(&self, _session_id: &str) -> Vec<SessionConfigOption> {
        Vec::new()
    }
    /// Apply a client-initiated `session/set_config_option` change and return the refreshed options.
    fn set_session_config_option(
        &self,
        _request: SetSessionConfigOptionRequest,
    ) -> anyhow::Result<Vec<SessionConfigOption>> {
        anyhow::bail!("session configuration options are not supported")
    }
}

/// One-time approval callback `(title, arguments) -> allowed` used by hosts that forward
/// permission requests from nested agents.
pub type ApprovalHandler = Arc<dyn Fn(String, String) -> bool + Send + Sync>;

struct PermissionAsk {
    tool_call: ToolCallUpdate,
    reply: std::sync::mpsc::Sender<bool>,
}

/// The live channel of one prompt turn: ordered session updates, blocking permission
/// requests, and the client's cancellation flag.
#[derive(Clone)]
pub struct PromptTurn {
    updates: tokio::sync::mpsc::UnboundedSender<SessionUpdate>,
    permissions: tokio::sync::mpsc::UnboundedSender<PermissionAsk>,
    cancelled: Arc<AtomicBool>,
}

impl PromptTurn {
    fn channel() -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<SessionUpdate>,
        tokio::sync::mpsc::UnboundedReceiver<PermissionAsk>,
    ) {
        let (updates, updates_rx) = tokio::sync::mpsc::unbounded_channel();
        let (permissions, permissions_rx) = tokio::sync::mpsc::unbounded_channel();
        let turn = Self {
            updates,
            permissions,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        (turn, updates_rx, permissions_rx)
    }
    /// Stream a session update; updates reach the client before the turn's response.
    pub fn send(&self, update: SessionUpdate) {
        let _ = self.updates.send(update);
    }
    /// Stream a piece of the answer.
    pub fn message_chunk(&self, text: &str) {
        self.send(SessionUpdate::AgentMessageChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(text)),
        )));
    }
    /// Stream a piece of the model's reasoning.
    pub fn thought_chunk(&self, text: &str) {
        self.send(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
            ContentBlock::Text(TextContent::new(text)),
        )));
    }
    /// Ask the client to allow `tool_call` once. Blocks the worker thread; returns `false`
    /// when denied, cancelled, disconnected, or unanswered for five minutes.
    pub fn request_permission(&self, tool_call: ToolCallUpdate) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let (reply, answer) = std::sync::mpsc::channel();
        self.permissions
            .send(PermissionAsk { tool_call, reply })
            .is_ok()
            && answer.recv().unwrap_or(false)
            && !self.is_cancelled()
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    /// Shared flag set when the client sends `session/cancel`.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }
}

/// Run `work` with a turn that is not attached to a connection: permission requests are
/// answered by `decide` and every update is returned. For in-process callers and tests.
pub fn run_local_turn<T>(
    decide: impl Fn(&ToolCallUpdate) -> bool + Send + 'static,
    work: impl FnOnce(PromptTurn) -> T,
) -> (T, Vec<SessionUpdate>) {
    let (turn, mut updates, mut permissions) = PromptTurn::channel();
    let responder = std::thread::spawn(move || {
        while let Some(ask) = permissions.blocking_recv() {
            let _ = ask.reply.send(decide(&ask.tool_call));
        }
    });
    let result = work(turn);
    let _ = responder.join();
    let mut collected = Vec::new();
    while let Ok(update) = updates.try_recv() {
        collected.push(update);
    }
    (result, collected)
}

/// Concatenated answer text of streamed updates.
pub fn agent_text(updates: &[SessionUpdate]) -> String {
    updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) => Some(text.text.as_str()),
            _ => None,
        })
        .collect()
}

/// Run an ACP v1 server on standard input and output.
pub async fn serve_stdio(backend: Arc<dyn Backend>) -> agent_client_protocol::Result<()> {
    serve(backend, Stdio::new()).await
}

/// Serve on an ACP transport.
pub async fn serve(
    backend: Arc<dyn Backend>,
    transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Agent>,
) -> agent_client_protocol::Result<()> {
    use agent_client_protocol::v1::schema::{
        AgentCapabilities, Implementation, McpCapabilities, PromptCapabilities,
        SessionAdditionalDirectoriesCapabilities, SessionCapabilities,
    };
    let sessions = backend.clone();
    let config_options_backend = backend.clone();
    let prompts = backend;
    // Cancellation flags of the turns currently running, by session id.
    let running: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::default();
    let cancels = running.clone();
    Agent
        .v1()
        .name("meh")
        .on_receive_request(
            async move |init: InitializeRequest, responder, _| {
                responder.respond(
                    InitializeResponse::new(init.protocol_version)
                        .agent_info(
                            Implementation::new("meh", env!("CARGO_PKG_VERSION"))
                                .title("Meow Harness"),
                        )
                        .agent_capabilities(
                            AgentCapabilities::new()
                                .prompt_capabilities(PromptCapabilities::new().embedded_context(true))
                                .mcp_capabilities(McpCapabilities::new().http(true))
                                .session_capabilities(SessionCapabilities::new().additional_directories(
                                    SessionAdditionalDirectoriesCapabilities::new(),
                                )),
                        ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, _| {
                let backend = sessions.clone();
                // Session setup starts MCP servers and may discover models over the network.
                let created = tokio::task::spawn_blocking(move || {
                    backend.new_session(request).map(|id| {
                        let options = backend.session_config_options(&id);
                        (id, options)
                    })
                })
                .await;
                match created {
                    Ok(Ok((id, options))) => {
                        let mut response = NewSessionResponse::new(id);
                        if !options.is_empty() {
                            response = response.config_options(options);
                        }
                        responder.respond(response)
                    }
                    Ok(Err(error)) => responder.respond_with_internal_error(error),
                    Err(error) => responder.respond_with_internal_error(error),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionConfigOptionRequest, responder, _| {
                let backend = config_options_backend.clone();
                let result = tokio::task::spawn_blocking(move || {
                    backend.set_session_config_option(request)
                })
                .await;
                match result {
                    Ok(Ok(options)) => {
                        responder.respond(SetSessionConfigOptionResponse::new(options))
                    }
                    Ok(Err(error)) => responder.respond_with_internal_error(error),
                    Err(error) => responder.respond_with_internal_error(error),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: CancelNotification, _| {
                if let Some(flag) = cancels
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&notification.session_id.to_string()).cloned())
                {
                    flag.store(true, Ordering::Release);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection| {
                let backend = prompts.clone();
                let running = running.clone();
                let task_connection = connection.clone();
                connection.spawn(async move {
                    let session_id = request.session_id.clone();
                    let key = session_id.to_string();
                    let (turn, mut updates, mut permissions) = PromptTurn::channel();
                    let cancelled = turn.cancel_flag();
                    if let Ok(mut map) = running.lock() {
                        map.insert(key.clone(), cancelled.clone());
                    }
                    let mut task =
                        tokio::task::spawn_blocking(move || backend.prompt(request, turn));
                    let result = loop {
                        tokio::select! {
                            biased;
                            Some(update) = updates.recv() => {
                                task_connection.send_notification(SessionNotification::new(session_id.clone(), update))?;
                            }
                            Some(ask) = permissions.recv() => {
                                let options = vec![
                                    PermissionOption::new("allow", "Allow once", PermissionOptionKind::AllowOnce),
                                    PermissionOption::new("reject", "Reject once", PermissionOptionKind::RejectOnce),
                                ];
                                let request = RequestPermissionRequest::new(session_id.clone(), ask.tool_call, options);
                                let answer = tokio::time::timeout(PERMISSION_TIMEOUT, task_connection.send_request(request).block_task()).await;
                                let allowed = matches!(answer, Ok(Ok(response)) if matches!(response.outcome, RequestPermissionOutcome::Selected(ref selected) if selected.option_id.to_string() == "allow"));
                                let _ = ask.reply.send(allowed);
                            }
                            result = &mut task => break result,
                        }
                    };
                    // Everything the worker streamed must reach the client before the response.
                    while let Ok(update) = updates.try_recv() {
                        task_connection.send_notification(SessionNotification::new(session_id.clone(), update))?;
                    }
                    if let Ok(mut map) = running.lock() {
                        if map.get(&key).is_some_and(|flag| Arc::ptr_eq(flag, &cancelled)) {
                            map.remove(&key);
                        }
                    }
                    let was_cancelled = cancelled.load(Ordering::Acquire);
                    match result {
                        Ok(Ok(stop)) => responder.respond(PromptResponse::new(if was_cancelled { StopReason::Cancelled } else { stop })),
                        // ACP requires a `cancelled` stop reason, not an error, after session/cancel.
                        Ok(Err(_)) | Err(_) if was_cancelled => responder.respond(PromptResponse::new(StopReason::Cancelled)),
                        Ok(Err(error)) => responder.respond_with_internal_error(error),
                        Err(error) => responder.respond_with_internal_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(transport)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::v1::schema::{ContentBlock, TextContent};
    use agent_client_protocol::v1::ConnectionTo;
    use agent_client_protocol::{Channel, Client};
    struct Echo;
    impl Backend for Echo {
        fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<String> {
            Ok("test-session".into())
        }
        fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
            turn.message_chunk("hello");
            Ok(StopReason::EndTurn)
        }
    }
    struct Events(std::sync::Mutex<Vec<SessionNotification>>);
    impl ClientEvents for Events {
        fn update(&self, notification: SessionNotification) {
            self.0.lock().unwrap().push(notification);
        }
        fn permission(
            &self,
            _: agent_client_protocol::v1::schema::RequestPermissionRequest,
        ) -> agent_client_protocol::v1::schema::RequestPermissionResponse {
            use agent_client_protocol::v1::schema::{
                RequestPermissionOutcome, RequestPermissionResponse,
            };
            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
        }
    }
    struct ApprovalBackend;
    impl Backend for ApprovalBackend {
        fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<String> {
            Ok("approval-session".into())
        }
        fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
            use agent_client_protocol::v1::schema::ToolCallUpdateFields;
            let allowed = turn.request_permission(ToolCallUpdate::new(
                "call-1",
                ToolCallUpdateFields::new()
                    .title("write_file".to_string())
                    .raw_input(serde_json::json!({"path":"a"})),
            ));
            turn.message_chunk(if allowed { "allowed" } else { "denied" });
            Ok(StopReason::EndTurn)
        }
    }
    struct ApprovalClient {
        allow: bool,
        updates: std::sync::Mutex<Vec<String>>,
        requests: std::sync::atomic::AtomicUsize,
    }
    impl ClientEvents for ApprovalClient {
        fn update(&self, notification: SessionNotification) {
            if let SessionUpdate::AgentMessageChunk(chunk) = notification.update {
                if let ContentBlock::Text(text) = chunk.content {
                    self.updates.lock().unwrap().push(text.text);
                }
            }
        }
        fn permission(
            &self,
            request: agent_client_protocol::v1::schema::RequestPermissionRequest,
        ) -> agent_client_protocol::v1::schema::RequestPermissionResponse {
            use agent_client_protocol::v1::schema::{
                RequestPermissionOutcome, RequestPermissionResponse, SelectedPermissionOutcome,
            };
            self.requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(request.session_id.to_string(), "approval-session");
            assert_eq!(
                request.tool_call.fields.title.as_deref(),
                Some("write_file")
            );
            assert_eq!(
                request.tool_call.fields.raw_input.as_ref().unwrap()["path"],
                "a"
            );
            RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                SelectedPermissionOutcome::new(if self.allow { "allow" } else { "reject" }),
            ))
        }
    }
    #[tokio::test]
    async fn forwards_one_time_approval_without_blocking_connection() -> anyhow::Result<()> {
        for allow in [true, false] {
            let (server, client) = Channel::duplex();
            let events = Arc::new(ApprovalClient {
                allow,
                updates: Default::default(),
                requests: Default::default(),
            });
            let both = async {
                let (server_result, client_result) = tokio::join!(
                    serve(Arc::new(ApprovalBackend), server),
                    run_transport(
                        client,
                        NewSessionRequest::new("/tmp"),
                        vec![ContentBlock::Text(TextContent::new("work"))],
                        events.clone()
                    )
                );
                server_result?;
                client_result?;
                anyhow::Ok(())
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), both).await??;
            assert_eq!(events.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(
                events.updates.lock().unwrap().as_slice(),
                &[if allow { "allowed" } else { "denied" }]
            );
        }
        Ok(())
    }
    #[tokio::test]
    async fn persistent_session_processes_multiple_turns() -> anyhow::Result<()> {
        let (server, client) = Channel::duplex();
        let events = Arc::new(Events(std::sync::Mutex::new(Vec::new())));
        let (handle, turns) = session_channel(2);
        let requests = async move {
            for text in ["first", "second"] {
                let response = handle
                    .prompt(vec![ContentBlock::Text(TextContent::new(text))])
                    .await?;
                assert_eq!(response.stop_reason, StopReason::EndTurn);
            }
            anyhow::Ok(())
        };
        let (server_result, client_result, requests_result) = tokio::join!(
            serve(Arc::new(Echo), server),
            drive_session(
                client,
                NewSessionRequest::new("/tmp"),
                events.clone(),
                turns
            ),
            requests
        );
        server_result?;
        client_result?;
        requests_result?;
        let updates = events.0.lock().unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].session_id, updates[1].session_id);
        Ok(())
    }
    #[tokio::test]
    async fn client_does_not_send_additional_roots_without_advertised_support() -> anyhow::Result<()>
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct NoRoots(AtomicUsize);
        impl Backend for NoRoots {
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok("unexpected".into())
            }
            fn prompt(&self, _: PromptRequest, _: PromptTurn) -> anyhow::Result<StopReason> {
                unreachable!()
            }
        }
        // A transport peer with default capabilities (unlike this server) advertises no roots.
        let backend = Arc::new(NoRoots(AtomicUsize::new(0)));
        let (server, client) = Channel::duplex();
        let agent = agent_client_protocol::Agent
            .v1()
            .on_receive_request(
                async |request: InitializeRequest, responder, _| {
                    responder.respond(InitializeResponse::new(request.protocol_version))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let backend = backend.clone();
                    async move |request: NewSessionRequest, responder, _| {
                        let id = backend.new_session(request).unwrap();
                        responder.respond(NewSessionResponse::new(id))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(server);
        let events = Arc::new(Events(std::sync::Mutex::new(Vec::new())));
        let client = run_transport(
            client,
            NewSessionRequest::new("/tmp").additional_directories(vec!["/tmp".into()]),
            vec![ContentBlock::Text(TextContent::new("hello"))],
            events,
        );
        let (server_result, client_result) =
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(agent, client)
            })
            .await?;
        let _ = server_result;
        assert!(client_result.is_err());
        assert_eq!(backend.0.load(Ordering::SeqCst), 0);
        Ok(())
    }
    #[tokio::test]
    async fn client_runs_session_and_receives_updates() -> agent_client_protocol::Result<()> {
        let (server, client) = Channel::duplex();
        let events = Arc::new(Events(std::sync::Mutex::new(Vec::new())));
        let (server_result, result) = tokio::join!(
            serve(Arc::new(Echo), server),
            run_transport(
                client,
                NewSessionRequest::new("/tmp"),
                vec![ContentBlock::Text(TextContent::new("hello"))],
                events.clone()
            )
        );
        assert_eq!(result?.stop_reason, StopReason::EndTurn);
        server_result?;
        assert_eq!(events.0.lock().unwrap().len(), 1);
        Ok(())
    }
    #[tokio::test]
    async fn handshake_self_test() {
        let report = self_test_in_process(Arc::new(Echo)).await.unwrap();
        assert_eq!(report.protocol_version, "1");
        assert_eq!(report.agent_name.as_deref(), Some("meh"));
        assert!(report.agent_version.is_some());
        assert!(report.mcp_http);
    }

    #[tokio::test]
    async fn session_exposes_and_updates_config_options() -> anyhow::Result<()> {
        use agent_client_protocol::v1::schema::{
            SessionConfigKind, SessionConfigOptionCategory, SessionConfigSelectOption,
            SessionConfigSelectOptions,
        };
        struct ConfigurableBackend(std::sync::Mutex<String>);
        impl Backend for ConfigurableBackend {
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<String> {
                Ok("cfg-session".into())
            }
            fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
                turn.message_chunk(&self.0.lock().unwrap());
                Ok(StopReason::EndTurn)
            }
            fn session_config_options(&self, _: &str) -> Vec<SessionConfigOption> {
                let current = self.0.lock().unwrap().clone();
                vec![SessionConfigOption::select(
                    "model",
                    "Model",
                    current,
                    vec![
                        SessionConfigSelectOption::new("p:m1", "Model One"),
                        SessionConfigSelectOption::new("p:m2", "Model Two"),
                    ],
                )
                .category(SessionConfigOptionCategory::Model)]
            }
            fn set_session_config_option(
                &self,
                request: SetSessionConfigOptionRequest,
            ) -> anyhow::Result<Vec<SessionConfigOption>> {
                assert_eq!(request.config_id.to_string(), "model");
                let next = request
                    .value
                    .as_value_id()
                    .ok_or_else(|| anyhow::anyhow!("expected value id"))?
                    .to_string();
                *self.0.lock().unwrap() = next;
                Ok(self.session_config_options(&request.session_id.to_string()))
            }
        }
        let backend = Arc::new(ConfigurableBackend(std::sync::Mutex::new("p:m1".into())));
        let (server, client) = Channel::duplex();
        let server_future = serve(backend, server);
        let client_future =
            Client
                .v1()
                .connect_with(client, |connection: ConnectionTo<Agent>| async move {
                    connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    let session = connection
                        .send_request(NewSessionRequest::new("/tmp"))
                        .block_task()
                        .await?;
                    let options = session.config_options.expect("model options");
                    assert_eq!(options.len(), 1);
                    assert_eq!(
                        options[0].category,
                        Some(SessionConfigOptionCategory::Model)
                    );
                    match &options[0].kind {
                        SessionConfigKind::Select(select) => {
                            assert_eq!(select.current_value.to_string(), "p:m1");
                            match &select.options {
                                SessionConfigSelectOptions::Ungrouped(items) => {
                                    assert_eq!(items.len(), 2);
                                }
                                _ => panic!("expected ungrouped"),
                            }
                        }
                        _ => panic!("expected select"),
                    }
                    let updated = connection
                        .send_request(SetSessionConfigOptionRequest::new(
                            session.session_id,
                            "model",
                            "p:m2",
                        ))
                        .block_task()
                        .await?;
                    match &updated.config_options[0].kind {
                        SessionConfigKind::Select(select) => {
                            assert_eq!(select.current_value.to_string(), "p:m2");
                        }
                        _ => panic!("expected select"),
                    }
                    Ok(())
                });
        let (server_result, client_result) = tokio::join!(server_future, client_future);
        client_result?;
        server_result?;
        Ok(())
    }
    #[tokio::test]
    async fn initialize_session_and_prompt() -> agent_client_protocol::Result<()> {
        let (server, client) = Channel::duplex();
        let server_future = serve(Arc::new(Echo), server);
        let client_future =
            Client
                .v1()
                .connect_with(client, |connection: ConnectionTo<Agent>| async move {
                    let init = connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    assert_eq!(init.protocol_version, ProtocolVersion::V1);
                    assert!(init.agent_capabilities.mcp_capabilities.http);
                    assert!(init
                        .agent_capabilities
                        .session_capabilities
                        .additional_directories
                        .is_some());
                    assert!(!init.agent_capabilities.mcp_capabilities.sse);
                    let session = connection
                        .send_request(NewSessionRequest::new("/tmp"))
                        .block_task()
                        .await?;
                    let response = connection
                        .send_request(PromptRequest::new(
                            session.session_id,
                            vec![ContentBlock::Text(TextContent::new("hello"))],
                        ))
                        .block_task()
                        .await?;
                    assert_eq!(response.stop_reason, StopReason::EndTurn);
                    Ok(())
                });
        let (server_result, client_result) = tokio::join!(server_future, client_future);
        client_result?;
        server_result?;
        Ok(())
    }
    #[tokio::test]
    async fn streams_updates_before_response_and_honours_session_cancel() -> anyhow::Result<()> {
        /// Streams one chunk, then works until the client cancels.
        struct Slow;
        impl Backend for Slow {
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<String> {
                Ok("slow".into())
            }
            fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
                turn.thought_chunk("planning");
                turn.message_chunk("partial");
                let started = std::time::Instant::now();
                while !turn.is_cancelled() {
                    anyhow::ensure!(
                        started.elapsed() < Duration::from_secs(5),
                        "never cancelled"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                anyhow::bail!("interrupted")
            }
        }
        let events = Arc::new(Events(std::sync::Mutex::new(Vec::new())));
        let (server, client) = Channel::duplex();
        let recorded = events.clone();
        let client_future = Client
            .v1()
            .on_receive_notification(
                async move |notification: SessionNotification, _| {
                    recorded.update(notification);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client, |connection: ConnectionTo<Agent>| async move {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let session = connection
                    .send_request(NewSessionRequest::new("/tmp"))
                    .block_task()
                    .await?;
                let prompt = connection.send_request(PromptRequest::new(
                    session.session_id.clone(),
                    vec![ContentBlock::Text(TextContent::new("go"))],
                ));
                tokio::time::sleep(Duration::from_millis(100)).await;
                connection.send_notification(CancelNotification::new(session.session_id))?;
                let response = prompt.block_task().await?;
                assert_eq!(response.stop_reason, StopReason::Cancelled);
                Ok(())
            });
        let (server_result, client_result) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(serve(Arc::new(Slow), server), client_future)
        })
        .await?;
        client_result?;
        server_result?;
        let updates: Vec<_> = events
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|n| n.update.clone())
            .collect();
        assert!(matches!(updates[0], SessionUpdate::AgentThoughtChunk(_)));
        assert_eq!(agent_text(&updates), "partial");
        Ok(())
    }
}

/// Callbacks invoked for an external agent's updates and permission requests.
/// Permission decisions are supplied by the host and are never implicitly approved.
pub trait ClientEvents: Send + Sync + 'static {
    /// Called when the ACP session has been established.
    fn session_ready(&self) {}
    fn update(&self, notification: agent_client_protocol::v1::schema::SessionNotification);
    fn permission(
        &self,
        request: agent_client_protocol::v1::schema::RequestPermissionRequest,
    ) -> agent_client_protocol::v1::schema::RequestPermissionResponse;
}

/// Start an external ACP command, create a session and send one prompt.
/// The caller can include MCP servers in `session` and should retain conversation state
/// itself if it needs more than one turn.
pub async fn run_agent(
    command: &str,
    session: NewSessionRequest,
    prompt: Vec<agent_client_protocol::v1::schema::ContentBlock>,
    events: Arc<dyn ClientEvents>,
) -> agent_client_protocol::Result<PromptResponse> {
    use std::str::FromStr;
    let agent = agent_client_protocol::AcpAgent::from_str(command)?;
    run_transport(agent, session, prompt, events).await
}

/// Run a single ACP session on an existing transport.
pub async fn run_transport(
    transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Client>,
    session: NewSessionRequest,
    prompt: Vec<agent_client_protocol::v1::schema::ContentBlock>,
    events: Arc<dyn ClientEvents>,
) -> agent_client_protocol::Result<PromptResponse> {
    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::v1::{
        schema::{RequestPermissionRequest, SessionNotification},
        ConnectionTo,
    };
    use agent_client_protocol::Client;
    use std::sync::Mutex;
    let updates = events.clone();
    let permissions = events;
    let output = Arc::new(Mutex::new(None));
    let result = output.clone();
    Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _| {
                updates.update(notification);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _| {
                responder.respond(permissions.permission(request))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(
            transport,
            move |connection: ConnectionTo<Agent>| async move {
                let initialized = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                if !session.additional_directories.is_empty()
                    && initialized
                        .agent_capabilities
                        .session_capabilities
                        .additional_directories
                        .is_none()
                {
                    return Err(agent_client_protocol::Error::internal_error()
                        .data("ACP agent does not support additional workspace directories"));
                }
                let session = connection.send_request(session).block_task().await?;
                let response = connection
                    .send_request(PromptRequest::new(session.session_id, prompt))
                    .block_task()
                    .await?;
                *result.lock().expect("ACP response lock poisoned") = Some(response);
                Ok(())
            },
        )
        .await?;
    let response = output
        .lock()
        .expect("ACP response lock poisoned")
        .take()
        .expect("ACP prompt completed without a response");
    Ok(response)
}

/// A sender for turns in one ACP session. Drop all senders to close the session.
#[derive(Clone)]
pub struct SessionHandle {
    tx: tokio::sync::mpsc::Sender<Turn>,
}
struct Turn {
    prompt: Vec<agent_client_protocol::v1::schema::ContentBlock>,
    response: tokio::sync::oneshot::Sender<agent_client_protocol::Result<PromptResponse>>,
}
/// Receiver passed to the session driver. It must be driven for prompts to complete.
pub struct SessionTurns(tokio::sync::mpsc::Receiver<Turn>);

/// Create an ACP session queue; run `drive_agent_session` concurrently with its use.
pub fn session_channel(capacity: usize) -> (SessionHandle, SessionTurns) {
    let (tx, rx) = tokio::sync::mpsc::channel(capacity.max(1));
    (SessionHandle { tx }, SessionTurns(rx))
}
impl SessionHandle {
    /// Submit a turn and await its response. Turns are processed in order.
    pub async fn prompt(
        &self,
        prompt: Vec<agent_client_protocol::v1::schema::ContentBlock>,
    ) -> anyhow::Result<PromptResponse> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Turn {
                prompt,
                response: tx,
            })
            .await
            .map_err(|_| anyhow::anyhow!("ACP session closed"))?;
        rx.await
            .map_err(|_| anyhow::anyhow!("ACP session closed before responding"))?
            .map_err(anyhow::Error::from)
    }
}

/// Spawn a command and drive a session until all handles are dropped.
pub async fn drive_agent_session(
    command: &str,
    session: NewSessionRequest,
    events: Arc<dyn ClientEvents>,
    turns: SessionTurns,
) -> agent_client_protocol::Result<()> {
    use std::str::FromStr;
    let agent = agent_client_protocol::AcpAgent::from_str(command)?;
    drive_session(agent, session, events, turns).await
}

/// Drive a multi-turn ACP session on an existing transport.
pub async fn drive_session(
    transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Client>,
    session: NewSessionRequest,
    events: Arc<dyn ClientEvents>,
    mut turns: SessionTurns,
) -> agent_client_protocol::Result<()> {
    use agent_client_protocol::v1::{
        schema::{RequestPermissionRequest, SessionNotification},
        ConnectionTo,
    };
    use agent_client_protocol::{schema::ProtocolVersion, Client};
    let updates = events.clone();
    let ready_events = events.clone();
    Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _| {
                updates.update(notification);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _| {
                responder.respond(events.permission(request))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(
            transport,
            move |connection: ConnectionTo<Agent>| async move {
                let initialized = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                if !session.additional_directories.is_empty()
                    && initialized
                        .agent_capabilities
                        .session_capabilities
                        .additional_directories
                        .is_none()
                {
                    return Err(agent_client_protocol::Error::internal_error()
                        .data("ACP agent does not support additional workspace directories"));
                }
                let session = connection.send_request(session).block_task().await?;
                ready_events.session_ready();
                while let Some(turn) = turns.0.recv().await {
                    let result = connection
                        .send_request(PromptRequest::new(session.session_id.clone(), turn.prompt))
                        .block_task()
                        .await;
                    let _ = turn.response.send(result);
                }
                Ok(())
            },
        )
        .await
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AcpHandshakeReport {
    pub protocol_version: String,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub mcp_http: bool,
    pub load_session: bool,
    pub elapsed_ms: u64,
}
pub async fn handshake_transport(
    transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Client>,
) -> agent_client_protocol::Result<AcpHandshakeReport> {
    use agent_client_protocol::{schema::ProtocolVersion, v1::ConnectionTo, Client};
    let start = std::time::Instant::now();
    let output = Arc::new(std::sync::Mutex::new(None));
    let result = output.clone();
    Client
        .v1()
        .connect_with(
            transport,
            move |connection: ConnectionTo<Agent>| async move {
                let init = connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                *result.lock().expect("handshake lock") = Some(AcpHandshakeReport {
                    protocol_version: init.protocol_version.to_string(),
                    agent_name: init.agent_info.as_ref().map(|v| v.name.clone()),
                    agent_version: init.agent_info.as_ref().map(|v| v.version.clone()),
                    mcp_http: init.agent_capabilities.mcp_capabilities.http,
                    load_session: init.agent_capabilities.load_session,
                    elapsed_ms: start.elapsed().as_millis().min(u64::MAX as u128) as u64,
                });
                Ok(())
            },
        )
        .await?;
    let report = output
        .lock()
        .expect("handshake lock")
        .take()
        .expect("handshake response");
    Ok(report)
}
pub async fn handshake_command(
    command: &std::path::Path,
    args: &[String],
    timeout: std::time::Duration,
) -> anyhow::Result<AcpHandshakeReport> {
    let agent = agent_client_protocol::AcpAgent::new(
        agent_client_protocol::AcpAgentConfig::new(command.to_path_buf()).args(args.to_vec()),
    );
    Ok(tokio::time::timeout(timeout, handshake_transport(agent)).await??)
}
pub async fn self_test_in_process(backend: Arc<dyn Backend>) -> anyhow::Result<AcpHandshakeReport> {
    let (server, client) = agent_client_protocol::Channel::duplex();
    let (server_result, report) = tokio::join!(serve(backend, server), handshake_transport(client));
    server_result?;
    Ok(report?)
}
