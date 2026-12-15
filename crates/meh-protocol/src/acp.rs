//! ACP v1 over stdio. The agent side (`meh --acp`) is driven by a host-supplied [`Backend`];
//! the client side drives external ACP agents. Session state and model routing belong to the host.
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse, ContentBlock,
    ContentChunk, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, McpCapabilities, Meta,
    NewSessionRequest, NewSessionResponse, PermissionOption, PermissionOptionKind,
    PromptCapabilities, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionRequest, ResumeSessionRequest, ResumeSessionResponse,
    SessionAdditionalDirectoriesCapabilities, SessionCapabilities, SessionConfigOption,
    SessionModeState, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse, StopReason,
    TextContent, ToolCallUpdate,
};
use agent_client_protocol::{Agent, Stdio};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

/// How long a permission request may wait for the client before it is treated as rejected.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// What a session setup request (`session/new`, `load`, `resume`) answers.
#[derive(Debug, Clone)]
pub struct SessionSetup {
    pub session_id: String,
    pub modes: Option<SessionModeState>,
    pub config_options: Vec<SessionConfigOption>,
}

impl SessionSetup {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            modes: None,
            config_options: Vec::new(),
        }
    }
}

/// Capabilities of an agent that only supports the baseline session lifecycle.
pub fn baseline_capabilities() -> AgentCapabilities {
    AgentCapabilities::new()
        .prompt_capabilities(PromptCapabilities::new().embedded_context(true))
        .mcp_capabilities(McpCapabilities::new().http(true))
        .session_capabilities(
            SessionCapabilities::new()
                .additional_directories(SessionAdditionalDirectoriesCapabilities::new()),
        )
}

/// The host side of `meh --acp`. Methods run on blocking worker threads.
pub trait Backend: Send + Sync + 'static {
    /// Capabilities advertised in the `initialize` response.
    fn capabilities(&self) -> AgentCapabilities {
        baseline_capabilities()
    }
    /// The client's `initialize` request (its name and capabilities), before any session.
    fn initialize(&self, _request: &InitializeRequest) {}
    fn new_session(&self, request: NewSessionRequest) -> anyhow::Result<SessionSetup>;
    /// Reopen a stored session. The returned updates replay its history to the client.
    fn load_session(
        &self,
        _request: LoadSessionRequest,
    ) -> anyhow::Result<(SessionSetup, Vec<SessionUpdate>)> {
        anyhow::bail!("session/load is not supported")
    }
    /// Reopen a stored session without replaying its history.
    fn resume_session(&self, _request: ResumeSessionRequest) -> anyhow::Result<SessionSetup> {
        anyhow::bail!("session/resume is not supported")
    }
    fn list_sessions(&self, _request: ListSessionsRequest) -> anyhow::Result<ListSessionsResponse> {
        anyhow::bail!("session/list is not supported")
    }
    /// Release a session's resources. Its stored history stays loadable.
    fn close_session(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn set_session_mode(&self, _request: SetSessionModeRequest) -> anyhow::Result<()> {
        anyhow::bail!("session modes are not supported")
    }
    /// Apply a `session/set_config_option` change and return the refreshed options.
    fn set_session_config_option(
        &self,
        _request: SetSessionConfigOptionRequest,
    ) -> anyhow::Result<Vec<SessionConfigOption>> {
        anyhow::bail!("session configuration options are not supported")
    }
    /// Run one prompt turn. Output, tool progress and permission requests go through `turn`;
    /// return once `turn.is_cancelled()` is observed (the client already got `cancelled`).
    fn prompt(&self, request: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason>;
}

/// One-time approval callback `(title, arguments) -> allowed` used by hosts that forward
/// permission requests from nested agents.
pub type ApprovalHandler = Arc<dyn Fn(String, String) -> bool + Send + Sync>;

/// The client's answer to a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Allowed this one time.
    Once,
    /// Allowed, and the client asked not to be asked again for this kind of operation.
    Always,
    /// Rejected, cancelled, timed out, or the client went away.
    Rejected,
}

impl Approval {
    pub fn allowed(self) -> bool {
        self != Self::Rejected
    }
}

const ALLOW_ONCE: &str = "allow";
const ALLOW_ALWAYS: &str = "allow-always";
const REJECT: &str = "reject";

/// Options offered for a permission request; `always` names what "always allow" covers.
pub fn permission_options(always: Option<&str>) -> Vec<PermissionOption> {
    let mut options = vec![PermissionOption::new(
        ALLOW_ONCE,
        "Allow",
        PermissionOptionKind::AllowOnce,
    )];
    if let Some(scope) = always {
        options.push(PermissionOption::new(
            ALLOW_ALWAYS,
            format!("Always allow {scope} in this session"),
            PermissionOptionKind::AllowAlways,
        ));
    }
    options.push(PermissionOption::new(
        REJECT,
        "Reject",
        PermissionOptionKind::RejectOnce,
    ));
    options
}

fn approval_of(outcome: &RequestPermissionOutcome) -> Approval {
    match outcome {
        RequestPermissionOutcome::Selected(selected) => match &*selected.option_id.0 {
            ALLOW_ONCE => Approval::Once,
            ALLOW_ALWAYS => Approval::Always,
            _ => Approval::Rejected,
        },
        _ => Approval::Rejected,
    }
}

struct PermissionAsk {
    tool_call: ToolCallUpdate,
    options: Vec<PermissionOption>,
    reply: std::sync::mpsc::Sender<Approval>,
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
    /// Nothing is sent once the turn was cancelled.
    pub fn send(&self, update: SessionUpdate) {
        if !self.is_cancelled() {
            let _ = self.updates.send(update);
        }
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
    /// Ask the client to allow `tool_call`. `always` (such as "file edits") adds an
    /// "always allow" option. Blocks the worker thread until the client answers.
    pub fn request_permission(&self, tool_call: ToolCallUpdate, always: Option<&str>) -> Approval {
        if self.is_cancelled() {
            return Approval::Rejected;
        }
        let (reply, answer) = std::sync::mpsc::channel();
        let asked = self
            .permissions
            .send(PermissionAsk {
                tool_call,
                options: permission_options(always),
                reply,
            })
            .is_ok();
        let approval = if asked {
            answer.recv().unwrap_or(Approval::Rejected)
        } else {
            Approval::Rejected
        };
        if self.is_cancelled() {
            Approval::Rejected
        } else {
            approval
        }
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
    decide: impl Fn(&ToolCallUpdate, &[PermissionOption]) -> Approval + Send + 'static,
    work: impl FnOnce(PromptTurn) -> T,
) -> (T, Vec<SessionUpdate>) {
    let (turn, mut updates, mut permissions) = PromptTurn::channel();
    let responder = std::thread::spawn(move || {
        while let Some(ask) = permissions.blocking_recv() {
            let _ = ask.reply.send(decide(&ask.tool_call, &ask.options));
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

/// `_meta` marking a replayed history update (`session/load`).
fn replay_meta() -> Meta {
    let mut meta = Meta::new();
    meta.insert("isReplay".into(), serde_json::Value::Bool(true));
    meta
}

/// Run an ACP v1 server on standard input and output.
pub async fn serve_stdio(backend: Arc<dyn Backend>) -> agent_client_protocol::Result<()> {
    serve(backend, Stdio::new()).await
}

/// Run `work` on a blocking thread and flatten join failures into the error.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| anyhow::anyhow!("worker failed: {error}"))?
}

/// Error text for the client: the whole cause chain.
fn describe(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

/// A running turn: its cancellation flag and the signal that wakes its forwarding loop.
#[derive(Clone)]
struct Running {
    cancelled: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
}

type RunningTurns = Arc<Mutex<HashMap<String, Running>>>;

fn cancel_running(running: &RunningTurns, session_id: &str) {
    if let Some(turn) = running
        .lock()
        .ok()
        .and_then(|map| map.get(session_id).cloned())
    {
        turn.cancelled.store(true, Ordering::Release);
        turn.wake.notify_one();
    }
}

/// Serve on an ACP transport.
pub async fn serve(
    backend: Arc<dyn Backend>,
    transport: impl agent_client_protocol::ConnectTo<agent_client_protocol::Agent>,
) -> agent_client_protocol::Result<()> {
    let running: RunningTurns = Arc::default();
    let init_backend = backend.clone();
    let new_backend = backend.clone();
    let load_backend = backend.clone();
    let resume_backend = backend.clone();
    let list_backend = backend.clone();
    let close_backend = backend.clone();
    let close_running = running.clone();
    let mode_backend = backend.clone();
    let config_backend = backend.clone();
    let cancel_running_turns = running.clone();
    let prompt_backend = backend;
    Agent
        .v1()
        .name("meh")
        .on_receive_request(
            async move |init: InitializeRequest, responder, _| {
                let backend = init_backend.clone();
                let version = init.protocol_version;
                let capabilities = blocking(move || {
                    backend.initialize(&init);
                    Ok(backend.capabilities())
                })
                .await
                .unwrap_or_else(|_| baseline_capabilities());
                responder.respond(
                    InitializeResponse::new(version)
                        .agent_info(
                            Implementation::new("meh", env!("CARGO_PKG_VERSION"))
                                .title("Meow Harness"),
                        )
                        .agent_capabilities(capabilities),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, _| {
                let backend = new_backend.clone();
                match blocking(move || backend.new_session(request)).await {
                    Ok(setup) => {
                        let mut response =
                            NewSessionResponse::new(setup.session_id).modes(setup.modes);
                        if !setup.config_options.is_empty() {
                            response = response.config_options(setup.config_options);
                        }
                        responder.respond(response)
                    }
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: LoadSessionRequest, responder, connection| {
                let backend = load_backend.clone();
                match blocking(move || backend.load_session(request)).await {
                    Ok((setup, replay)) => {
                        // History reaches the client before the response, as ACP requires.
                        for update in replay {
                            connection.send_notification(
                                SessionNotification::new(setup.session_id.clone(), update)
                                    .meta(replay_meta()),
                            )?;
                        }
                        let mut response = LoadSessionResponse::new().modes(setup.modes);
                        if !setup.config_options.is_empty() {
                            response = response.config_options(setup.config_options);
                        }
                        responder.respond(response)
                    }
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ResumeSessionRequest, responder, _| {
                let backend = resume_backend.clone();
                match blocking(move || backend.resume_session(request)).await {
                    Ok(setup) => {
                        let mut response = ResumeSessionResponse::new().modes(setup.modes);
                        if !setup.config_options.is_empty() {
                            response = response.config_options(setup.config_options);
                        }
                        responder.respond(response)
                    }
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: ListSessionsRequest, responder, _| {
                let backend = list_backend.clone();
                match blocking(move || backend.list_sessions(request)).await {
                    Ok(response) => responder.respond(response),
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: CloseSessionRequest, responder, _| {
                let id = request.session_id.to_string();
                cancel_running(&close_running, &id);
                let backend = close_backend.clone();
                match blocking(move || backend.close_session(&id)).await {
                    Ok(()) => responder.respond(CloseSessionResponse::new()),
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionModeRequest, responder, _| {
                let backend = mode_backend.clone();
                match blocking(move || backend.set_session_mode(request)).await {
                    Ok(()) => responder.respond(SetSessionModeResponse::new()),
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SetSessionConfigOptionRequest, responder, _| {
                let backend = config_backend.clone();
                match blocking(move || backend.set_session_config_option(request)).await {
                    Ok(options) => responder.respond(SetSessionConfigOptionResponse::new(options)),
                    Err(error) => responder.respond_with_internal_error(describe(&error)),
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: CancelNotification, _| {
                cancel_running(&cancel_running_turns, &notification.session_id.to_string());
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection| {
                let backend = prompt_backend.clone();
                let running = running.clone();
                let task_connection = connection.clone();
                connection.spawn(async move {
                    let session_id = request.session_id.clone();
                    let key = session_id.to_string();
                    let (turn, mut updates, mut permissions) = PromptTurn::channel();
                    let this = Running {
                        cancelled: turn.cancel_flag(),
                        wake: Arc::new(tokio::sync::Notify::new()),
                    };
                    if let Ok(mut map) = running.lock() {
                        map.insert(key.clone(), this.clone());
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
                                let request = RequestPermissionRequest::new(session_id.clone(), ask.tool_call, ask.options);
                                let answer = tokio::time::timeout(PERMISSION_TIMEOUT, task_connection.send_request(request).block_task()).await;
                                let approval = match answer {
                                    Ok(Ok(response)) => approval_of(&response.outcome),
                                    _ => Approval::Rejected,
                                };
                                let _ = ask.reply.send(approval);
                            }
                            _ = this.wake.notified(), if !this.cancelled.load(Ordering::Acquire) => {}
                            result = &mut task => break Some(result),
                        }
                        if this.cancelled.load(Ordering::Acquire) {
                            // Answer `cancelled` right away; the worker winds down on its own
                            // and the session's next turn waits for it.
                            break None;
                        }
                    };
                    if let Some(result) = &result {
                        if result.is_ok() {
                            // Everything the worker streamed reaches the client before the response.
                            while let Ok(update) = updates.try_recv() {
                                task_connection.send_notification(SessionNotification::new(session_id.clone(), update))?;
                            }
                        }
                    }
                    if let Ok(mut map) = running.lock() {
                        if map.get(&key).is_some_and(|turn| Arc::ptr_eq(&turn.cancelled, &this.cancelled)) {
                            map.remove(&key);
                        }
                    }
                    let was_cancelled = this.cancelled.load(Ordering::Acquire);
                    match result {
                        None => responder.respond(PromptResponse::new(StopReason::Cancelled)),
                        Some(Ok(Ok(stop))) => responder.respond(PromptResponse::new(if was_cancelled { StopReason::Cancelled } else { stop })),
                        // ACP requires a `cancelled` stop reason, not an error, after session/cancel.
                        Some(Ok(Err(_)) | Err(_)) if was_cancelled => responder.respond(PromptResponse::new(StopReason::Cancelled)),
                        Some(Ok(Err(error))) => responder.respond_with_internal_error(describe(&error)),
                        Some(Err(error)) => responder.respond_with_internal_error(error),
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
        fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
            Ok(SessionSetup::new("test-session"))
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
        fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
            Ok(SessionSetup::new("approval-session"))
        }
        fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
            use agent_client_protocol::v1::schema::ToolCallUpdateFields;
            let approval = turn.request_permission(
                ToolCallUpdate::new(
                    "call-1",
                    ToolCallUpdateFields::new()
                        .title("write_file".to_string())
                        .raw_input(serde_json::json!({"path":"a"})),
                ),
                Some("file edits"),
            );
            turn.message_chunk(match approval {
                Approval::Once => "once",
                Approval::Always => "always",
                Approval::Rejected => "denied",
            });
            Ok(StopReason::EndTurn)
        }
    }
    struct ApprovalClient {
        choice: &'static str,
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
            let kinds: Vec<_> = request.options.iter().map(|o| o.kind).collect();
            assert_eq!(
                kinds,
                [
                    agent_client_protocol::v1::schema::PermissionOptionKind::AllowOnce,
                    agent_client_protocol::v1::schema::PermissionOptionKind::AllowAlways,
                    agent_client_protocol::v1::schema::PermissionOptionKind::RejectOnce
                ]
            );
            RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                SelectedPermissionOutcome::new(self.choice),
            ))
        }
    }
    #[tokio::test]
    async fn forwards_approval_choices_without_blocking_connection() -> anyhow::Result<()> {
        for (choice, expected) in [
            ("allow", "once"),
            ("allow-always", "always"),
            ("reject", "denied"),
        ] {
            let (server, client) = Channel::duplex();
            let events = Arc::new(ApprovalClient {
                choice,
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
            assert_eq!(events.updates.lock().unwrap().as_slice(), &[expected]);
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
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(SessionSetup::new("unexpected"))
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
                        let setup = backend.new_session(request).unwrap();
                        responder.respond(NewSessionResponse::new(setup.session_id))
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
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
                let mut setup = SessionSetup::new("cfg-session");
                setup.config_options = self.session_config_options();
                Ok(setup)
            }
            fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
                turn.message_chunk(&self.0.lock().unwrap());
                Ok(StopReason::EndTurn)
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
                Ok(self.session_config_options())
            }
        }
        impl ConfigurableBackend {
            fn session_config_options(&self) -> Vec<SessionConfigOption> {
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
    async fn cancel_is_answered_before_a_slow_worker_finishes() -> anyhow::Result<()> {
        /// Ignores cancellation for a long time, like a provider stream that cannot be aborted.
        struct Stubborn;
        impl Backend for Stubborn {
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
                Ok(SessionSetup::new("stubborn"))
            }
            fn prompt(&self, _: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
                std::thread::sleep(Duration::from_secs(3));
                turn.message_chunk("too late");
                Ok(StopReason::EndTurn)
            }
        }
        let events = Arc::new(Events(std::sync::Mutex::new(Vec::new())));
        let recorded = events.clone();
        let (server, client) = Channel::duplex();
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
                let cancelled_at = std::time::Instant::now();
                connection.send_notification(CancelNotification::new(session.session_id))?;
                let response = prompt.block_task().await?;
                assert_eq!(response.stop_reason, StopReason::Cancelled);
                assert!(cancelled_at.elapsed() < Duration::from_secs(2));
                Ok(())
            });
        let server_future = serve(Arc::new(Stubborn), server);
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                result = client_future => result,
                result = server_future => result,
            }
        })
        .await??;
        assert!(agent_text(
            &events
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|n| n.update.clone())
                .collect::<Vec<_>>()
        )
        .is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn load_session_replays_history_before_responding() -> anyhow::Result<()> {
        use agent_client_protocol::v1::schema::{ContentChunk, LoadSessionRequest};
        struct Stored;
        impl Backend for Stored {
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
                anyhow::bail!("unused")
            }
            fn load_session(
                &self,
                request: LoadSessionRequest,
            ) -> anyhow::Result<(SessionSetup, Vec<SessionUpdate>)> {
                Ok((
                    SessionSetup::new(request.session_id.to_string()),
                    vec![
                        SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("question"),
                        ))),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("answer"),
                        ))),
                    ],
                ))
            }
            fn prompt(&self, _: PromptRequest, _: PromptTurn) -> anyhow::Result<StopReason> {
                unreachable!()
            }
        }
        let events = Arc::new(Events(std::sync::Mutex::new(Vec::new())));
        let recorded = events.clone();
        let seen_at_response = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = seen_at_response.clone();
        let counted = events.clone();
        let (server, client) = Channel::duplex();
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
                connection
                    .send_request(LoadSessionRequest::new("stored-1", "/tmp"))
                    .block_task()
                    .await?;
                seen.store(counted.0.lock().unwrap().len(), Ordering::SeqCst);
                Ok(())
            });
        let (server_result, client_result) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(serve(Arc::new(Stored), server), client_future)
        })
        .await?;
        client_result?;
        server_result?;
        assert_eq!(seen_at_response.load(Ordering::SeqCst), 2);
        let events = events.0.lock().unwrap();
        assert_eq!(events[0].session_id.to_string(), "stored-1");
        assert_eq!(
            events[0].meta.as_ref().unwrap()["isReplay"],
            serde_json::Value::Bool(true)
        );
        Ok(())
    }

    #[tokio::test]
    async fn streams_updates_before_response_and_honours_session_cancel() -> anyhow::Result<()> {
        /// Streams one chunk, then works until the client cancels.
        struct Slow;
        impl Backend for Slow {
            fn new_session(&self, _: NewSessionRequest) -> anyhow::Result<SessionSetup> {
                Ok(SessionSetup::new("slow"))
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
