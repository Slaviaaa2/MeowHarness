//! ACP v1 stdio bridge; session state and model routing are owned by the host.
use agent_client_protocol::v1::schema::{
    ContentChunk, InitializeRequest, InitializeResponse, NewSessionRequest, NewSessionResponse,
    PromptRequest, PromptResponse, SessionNotification, SessionUpdate, StopReason,
};
use agent_client_protocol::{Agent, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

static NEXT_APPROVAL_ID: AtomicU64 = AtomicU64::new(1);

/// Host implements session creation and prompt execution, including permissions.
pub trait Backend: Send + Sync + 'static {
    fn new_session(&self, request: NewSessionRequest) -> anyhow::Result<String>;
    fn prompt(&self, request: PromptRequest) -> anyhow::Result<String>;
    fn prompt_with_approval(
        &self,
        request: PromptRequest,
        _approve: ApprovalHandler,
    ) -> anyhow::Result<String> {
        self.prompt(request)
    }
}

/// One-time approval callback supplied by the ACP connection.
pub type ApprovalHandler = Arc<dyn Fn(String, String) -> bool + Send + Sync>;

/// Run an ACP v1 server on standard input and output.
pub async fn serve_stdio(backend: Arc<dyn Backend>) -> agent_client_protocol::Result<()> {
    serve(backend, Stdio::new()).await
}

/// Serve on an ACP transport.
pub async fn serve(
    backend: Arc<dyn Backend>,
    transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Agent>,
) -> agent_client_protocol::Result<()> {
    let sessions = backend.clone();
    let prompts = backend;
    Agent
        .v1()
        .name("meh")
        .on_receive_request(
            async move |init: InitializeRequest, responder, _| {
                responder.respond(InitializeResponse::new(init.protocol_version).agent_info(agent_client_protocol::v1::schema::Implementation::new("meh", env!("CARGO_PKG_VERSION")).title("Meow Harness")).agent_capabilities(agent_client_protocol::v1::schema::AgentCapabilities::new().mcp_capabilities(agent_client_protocol::v1::schema::McpCapabilities::new().http(true)).session_capabilities(agent_client_protocol::v1::schema::SessionCapabilities::new().additional_directories(agent_client_protocol::v1::schema::SessionAdditionalDirectoriesCapabilities::new()))))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, _| match sessions
                .new_session(request)
            {
                Ok(id) => responder.respond(NewSessionResponse::new(id)),
                Err(error) => responder.respond_with_internal_error(error),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection| {
                let backend = prompts.clone();
                let task_connection = connection.clone();
                connection.spawn(async move {
                    use agent_client_protocol::v1::schema::{PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest, ToolCallUpdate, ToolCallUpdateFields};
                    let session_id = request.session_id.clone();
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, String, std::sync::mpsc::Sender<bool>)>();
                    let approve: ApprovalHandler = Arc::new(move |name, arguments| {
                        let (reply, answer) = std::sync::mpsc::channel();
                        tx.send((name, arguments, reply)).is_ok() && answer.recv().unwrap_or(false)
                    });
                    let mut task = tokio::task::spawn_blocking(move || backend.prompt_with_approval(request, approve));
                    loop {
                        tokio::select! {
                            result = &mut task => {
                                match result {
                                    Ok(Ok(text)) => {
                                        task_connection.send_notification(SessionNotification::new(session_id, SessionUpdate::AgentMessageChunk(ContentChunk::new(text.into()))))?;
                                        return responder.respond(PromptResponse::new(StopReason::EndTurn));
                                    }
                                    Ok(Err(error)) => return responder.respond_with_internal_error(error),
                                    Err(error) => return responder.respond_with_internal_error(error),
                                }
                            }
                            Some((name, arguments, reply)) = rx.recv() => {
                                let sequence = NEXT_APPROVAL_ID.fetch_add(1, Ordering::Relaxed);
                                let raw_input = serde_json::from_str(&arguments).unwrap_or(serde_json::Value::String(arguments));
                                let request = RequestPermissionRequest::new(session_id.clone(), ToolCallUpdate::new(format!("meh-{sequence}"), ToolCallUpdateFields::new().title(name).raw_input(raw_input)), vec![PermissionOption::new("allow", "Allow once", PermissionOptionKind::AllowOnce), PermissionOption::new("reject", "Reject once", PermissionOptionKind::RejectOnce)]);
                                let result = tokio::time::timeout(std::time::Duration::from_secs(300), task_connection.send_request(request).block_task()).await;
                                let allowed = matches!(result, Ok(Ok(response)) if matches!(response.outcome, RequestPermissionOutcome::Selected(ref selected) if selected.option_id.to_string() == "allow"));
                                let _ = reply.send(allowed);
                            }
                        }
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
        fn prompt(&self, _: PromptRequest) -> anyhow::Result<String> {
            Ok("hello".into())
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
        fn prompt(&self, _: PromptRequest) -> anyhow::Result<String> {
            unreachable!()
        }
        fn prompt_with_approval(
            &self,
            _: PromptRequest,
            approve: ApprovalHandler,
        ) -> anyhow::Result<String> {
            Ok(if approve("write_file".into(), r#"{"path":"a"}"#.into()) {
                "allowed"
            } else {
                "denied"
            }
            .into())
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
            fn prompt(&self, _: PromptRequest) -> anyhow::Result<String> {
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
    async fn handshake_self_test_and_snippets() {
        let report = self_test_in_process(Arc::new(Echo)).await.unwrap();
        assert_eq!(report.protocol_version, "1");
        assert_eq!(report.agent_name.as_deref(), Some("meh"));
        assert!(report.agent_version.is_some());
        assert!(report.mcp_http);
        let snippets = acp_client_snippets(std::path::Path::new("/tmp/a\"b"));
        let value: serde_json::Value = serde_json::from_str(&snippets.generic).unwrap();
        assert_eq!(value["command"], "/tmp/a\"b");
        assert_eq!(value["args"][0], "--acp");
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
pub struct AcpClientSnippets {
    pub t3_code: String,
    pub zed: String,
    pub generic: String,
}
pub fn acp_client_snippets(binary: &std::path::Path) -> AcpClientSnippets {
    let command = binary.to_string_lossy();
    let generic = serde_json::json!({"command": command, "args": ["--acp"], "env": {}});
    AcpClientSnippets {
        t3_code: serde_json::to_string_pretty(&serde_json::json!({"name": "Meow Harness (meh)", "kind": "acp", "command": command, "args": ["--acp"]})).unwrap(),
        zed: serde_json::to_string_pretty(&serde_json::json!({"agent_servers": {"Meow Harness": generic}})).unwrap(),
        generic: serde_json::to_string_pretty(&generic).unwrap(),
    }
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
