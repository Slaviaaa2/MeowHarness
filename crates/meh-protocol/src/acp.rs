//! ACP v1 stdio bridge; session state and model routing are owned by the host.
use agent_client_protocol::v1::schema::{
    ContentChunk, InitializeRequest, InitializeResponse, NewSessionRequest, NewSessionResponse,
    PromptRequest, PromptResponse, SessionConfigOption, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason,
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
    let config_options_backend = backend.clone();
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
                Ok(id) => {
                    let options = sessions.session_config_options(&id);
                    let mut response = NewSessionResponse::new(id);
                    if !options.is_empty() {
                        response = response.config_options(options);
                    }
                    responder.respond(response)
                }
                Err(error) => responder.respond_with_internal_error(error),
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
        let t3: serde_json::Value = serde_json::from_str(&snippets.t3_code).unwrap();
        assert_eq!(t3["providerInstances"]["meh"]["driver"], "acpRegistry");
        assert_eq!(
            t3["providerInstances"]["meh"]["config"]["commandPath"],
            "/tmp/a\"b"
        );
    }

    #[test]
    fn opencode_mcp_install_update_remove_round_trip() {
        assert_eq!(
            AcpClientTarget::parse("OpenCode"),
            Some(AcpClientTarget::OpenCode)
        );
        assert_eq!(
            AcpClientTarget::parse("oc"),
            Some(AcpClientTarget::OpenCode)
        );
        let dir = tempfile::tempdir().unwrap();
        let bin = std::path::Path::new("/opt/meh/bin/meh");

        // Missing file: created with `$schema` and the meow-harness MCP entry.
        let fresh = dir.path().join("nested").join("opencode.json");
        let outcome = install_acp_client_config(AcpClientTarget::OpenCode, &fresh, bin).unwrap();
        assert!(!outcome.updated);
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
        assert_eq!(root["$schema"], "https://opencode.ai/config.json");
        assert_eq!(
            root["mcp"]["meow-harness"],
            serde_json::json!({"type":"local","command":["/opt/meh/bin/meh","mcp","serve"],"enabled":true})
        );
        assert!(inspect_acp_client_config(AcpClientTarget::OpenCode, &fresh).configured);

        // Existing file: unrelated keys and MCP servers survive; a backup is written.
        let existing = dir.path().join("opencode.json");
        let original = serde_json::json!({
            "$schema": "https://opencode.ai/config.json",
            "theme": "sakura",
            "mcp": {"unityMCP": {"type":"remote","url":"http://127.0.0.1:8080/mcp","enabled":true}}
        });
        std::fs::write(&existing, serde_json::to_string_pretty(&original).unwrap()).unwrap();
        assert!(!inspect_acp_client_config(AcpClientTarget::OpenCode, &existing).configured);
        let outcome = install_acp_client_config(AcpClientTarget::OpenCode, &existing, bin).unwrap();
        assert!(outcome.backup_path.as_ref().is_some_and(|p| p.exists()));
        let second = install_acp_client_config(AcpClientTarget::OpenCode, &existing, bin).unwrap();
        assert!(second.updated);
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&existing).unwrap()).unwrap();
        assert_eq!(root["theme"], "sakura");
        assert_eq!(root["mcp"]["unityMCP"], original["mcp"]["unityMCP"]);
        assert!(root["mcp"]["meow-harness"].is_object());

        assert!(remove_acp_client_config(AcpClientTarget::OpenCode, &existing).unwrap());
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&existing).unwrap()).unwrap();
        assert!(root["mcp"].get("meow-harness").is_none());
        assert_eq!(root["mcp"]["unityMCP"], original["mcp"]["unityMCP"]);
        assert!(!remove_acp_client_config(AcpClientTarget::OpenCode, &existing).unwrap());

        // JSONC / invalid JSON is refused and left untouched.
        let jsonc = dir.path().join("jsonc.json");
        let raw = "{\n  // comment\n  \"mcp\": {}\n}\n";
        std::fs::write(&jsonc, raw).unwrap();
        assert!(install_acp_client_config(AcpClientTarget::OpenCode, &jsonc, bin).is_err());
        assert_eq!(std::fs::read_to_string(&jsonc).unwrap(), raw);
    }

    #[test]
    fn acp_client_config_install_update_and_remove_preserves_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let t3_settings = dir.path().join("t3-settings.json");
        std::fs::write(
            &t3_settings,
            serde_json::to_string_pretty(&serde_json::json!({
                "theme": "dark",
                "providerInstances": {
                    "codex": { "driver": "codex", "enabled": true }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let before = inspect_acp_client_config(AcpClientTarget::T3Code, &t3_settings);
        assert!(before.settings_exists);
        assert!(!before.configured);

        let bin = std::path::Path::new("/home/user/.local/bin/meh");
        let outcome =
            install_acp_client_config(AcpClientTarget::T3Code, &t3_settings, bin).unwrap();
        assert!(!outcome.updated);
        assert!(outcome.backup_path.as_ref().is_some_and(|p| p.is_file()));

        let after = inspect_acp_client_config(AcpClientTarget::T3Code, &t3_settings);
        assert!(after.configured);
        assert_eq!(
            after.configured_command.as_deref(),
            Some("/home/user/.local/bin/meh")
        );

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&t3_settings).unwrap()).unwrap();
        assert_eq!(raw["theme"], "dark");
        assert_eq!(raw["providerInstances"]["codex"]["driver"], "codex");
        assert_eq!(raw["providerInstances"]["meh"]["driver"], "acpRegistry");
        assert_eq!(raw["providerInstances"]["meh"]["config"]["source"], "local");
        assert_eq!(
            raw["providerInstances"]["meh"]["config"]["commandArgs"][0],
            "--acp"
        );

        // Second install reports `updated == true`.
        let second = install_acp_client_config(AcpClientTarget::T3Code, &t3_settings, bin).unwrap();
        assert!(second.updated);

        // Remove drops only `meh` and preserves `codex` & `theme`.
        assert!(remove_acp_client_config(AcpClientTarget::T3Code, &t3_settings).unwrap());
        let cleaned: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&t3_settings).unwrap()).unwrap();
        assert_eq!(cleaned["theme"], "dark");
        assert_eq!(cleaned["providerInstances"]["codex"]["driver"], "codex");
        assert!(cleaned["providerInstances"].get("meh").is_none());
        assert!(!remove_acp_client_config(AcpClientTarget::T3Code, &t3_settings).unwrap());

        // Zed install into a brand-new settings file creates parent directories and writes cleanly.
        let zed_settings = dir.path().join("zed").join("settings.json");
        let zed_out = install_acp_client_config(AcpClientTarget::Zed, &zed_settings, bin).unwrap();
        assert!(!zed_out.updated);
        assert!(zed_out.backup_path.is_none());
        let zed_status = inspect_acp_client_config(AcpClientTarget::Zed, &zed_settings);
        assert!(zed_status.configured);
        assert_eq!(
            zed_status.configured_command.as_deref(),
            Some("/home/user/.local/bin/meh")
        );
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
            fn prompt(&self, _: PromptRequest) -> anyhow::Result<String> {
                Ok(self.0.lock().unwrap().clone())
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
    pub opencode: String,
    pub generic: String,
}

/// Supported desktop/editor ACP clients that Meow Harness can auto-configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpClientTarget {
    T3Code,
    Zed,
    OpenCode,
}

impl AcpClientTarget {
    pub const ALL: [Self; 3] = [Self::T3Code, Self::Zed, Self::OpenCode];

    pub fn id(self) -> &'static str {
        match self {
            Self::T3Code => "t3-code",
            Self::Zed => "zed",
            Self::OpenCode => "opencode",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::T3Code => "T3 Code",
            Self::Zed => "Zed",
            Self::OpenCode => "OpenCode",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "t3-code" | "t3code" | "t3" => Some(Self::T3Code),
            "zed" => Some(Self::Zed),
            "opencode" | "open-code" | "oc" => Some(Self::OpenCode),
            _ => None,
        }
    }

    /// Default settings file path for this client on the current machine.
    pub fn default_settings_path(self) -> Option<std::path::PathBuf> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from);
        match self {
            Self::T3Code => {
                if let Some(t3_home) = std::env::var_os("T3_HOME").filter(|v| !v.is_empty()) {
                    return Some(
                        std::path::PathBuf::from(t3_home)
                            .join("userdata")
                            .join("settings.json"),
                    );
                }
                home.map(|h| h.join(".t3").join("userdata").join("settings.json"))
            }
            Self::Zed => {
                if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                    return Some(
                        std::path::PathBuf::from(xdg)
                            .join("zed")
                            .join("settings.json"),
                    );
                }
                home.map(|h| h.join(".config").join("zed").join("settings.json"))
            }
            Self::OpenCode => {
                if let Some(config) = std::env::var_os("OPENCODE_CONFIG").filter(|v| !v.is_empty())
                {
                    return Some(std::path::PathBuf::from(config));
                }
                if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                    return Some(
                        std::path::PathBuf::from(xdg)
                            .join("opencode")
                            .join("opencode.json"),
                    );
                }
                home.map(|h| h.join(".config").join("opencode").join("opencode.json"))
            }
        }
    }
}

/// Current installation state of Meow Harness inside an external ACP client's settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpClientStatus {
    pub target: AcpClientTarget,
    pub settings_path: std::path::PathBuf,
    pub settings_exists: bool,
    pub configured: bool,
    pub configured_command: Option<String>,
}

/// Outcome of writing or updating an external ACP client's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpInstallOutcome {
    pub target: AcpClientTarget,
    pub settings_path: std::path::PathBuf,
    pub backup_path: Option<std::path::PathBuf>,
    pub command_path: std::path::PathBuf,
    pub updated: bool,
}

/// Resolve the preferred `meh` binary path for external ACP clients.
/// Prefers an installed `~/.local/bin/meh` over a transient `target/{debug,release}/meh` build.
pub fn preferred_meh_binary() -> std::path::PathBuf {
    let current = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .unwrap_or_else(|_| std::path::PathBuf::from("meh"));
    let current_str = current.to_string_lossy();
    let looks_like_build_artifact = current_str.contains("/target/debug/")
        || current_str.contains("/target/release/")
        || current_str.contains("\\target\\debug\\")
        || current_str.contains("\\target\\release\\");
    if looks_like_build_artifact {
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            let installed = home.join(".local").join("bin").join("meh");
            if installed.is_file() {
                return installed;
            }
        }
    }
    current
}

fn t3_code_provider_instance_value(binary: &std::path::Path) -> serde_json::Value {
    let command = binary.to_string_lossy();
    serde_json::json!({
        "driver": "acpRegistry",
        "displayName": "Meow Harness",
        "enabled": true,
        "usageAccess": "allowed",
        "config": {
            "source": "local",
            "commandPath": command,
            "commandArgs": ["--acp"]
        }
    })
}

fn zed_agent_server_value(binary: &std::path::Path) -> serde_json::Value {
    let command = binary.to_string_lossy();
    serde_json::json!({
        "command": command,
        "args": ["--acp"],
        "env": {}
    })
}

pub fn acp_client_snippets(binary: &std::path::Path) -> AcpClientSnippets {
    let generic = zed_agent_server_value(binary);
    AcpClientSnippets {
        t3_code: serde_json::to_string_pretty(&serde_json::json!({
            "providerInstances": {
                "meh": t3_code_provider_instance_value(binary)
            }
        }))
        .unwrap(),
        zed: serde_json::to_string_pretty(&serde_json::json!({
            "agent_servers": {
                "Meow Harness": generic
            }
        }))
        .unwrap(),
        opencode: serde_json::to_string_pretty(&serde_json::json!({"mcp":{"meow-harness":{"type":"local","command":[binary.to_string_lossy(),"mcp","serve"],"enabled":true}}})).unwrap(),
        generic: serde_json::to_string_pretty(&generic).unwrap(),
    }
}

/// Inspect whether `settings_path` already configures Meow Harness as an ACP provider/server.
pub fn inspect_acp_client_config(
    target: AcpClientTarget,
    settings_path: &std::path::Path,
) -> AcpClientStatus {
    let settings_exists = settings_path.is_file();
    let parsed = settings_exists
        .then(|| std::fs::read_to_string(settings_path).ok())
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let configured_command = parsed.as_ref().and_then(|root| match target {
        AcpClientTarget::T3Code => root
            .get("providerInstances")
            .and_then(|v| v.get("meh"))
            .and_then(|entry| {
                entry
                    .get("config")
                    .and_then(|c| c.get("commandPath"))
                    .and_then(|s| s.as_str())
                    .or_else(|| entry.get("command").and_then(|s| s.as_str()))
            })
            .map(ToOwned::to_owned),
        AcpClientTarget::Zed => root
            .get("agent_servers")
            .and_then(|v| v.get("Meow Harness"))
            .and_then(|entry| entry.get("command"))
            .and_then(|s| s.as_str())
            .map(ToOwned::to_owned),
        AcpClientTarget::OpenCode => root
            .get("mcp")
            .and_then(|v| v.get("meow-harness"))
            .and_then(|entry| entry.get("command"))
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|s| s.as_str())
            .map(ToOwned::to_owned),
    });
    AcpClientStatus {
        target,
        settings_path: settings_path.to_path_buf(),
        settings_exists,
        configured: configured_command.is_some(),
        configured_command,
    }
}

fn read_json_object_or_empty(
    path: &std::path::Path,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
    if !path.exists() {
        return Ok(serde_json::Map::new());
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    let value: serde_json::Value = serde_json::from_str(&raw).map_err(|err| {
        anyhow::anyhow!(
            "{} is not valid JSON (refusing to overwrite): {err}",
            path.display()
        )
    })?;
    match value {
        serde_json::Value::Object(map) => Ok(map),
        _ => anyhow::bail!(
            "{} must contain a top-level JSON object (refusing to overwrite)",
            path.display()
        ),
    }
}

fn backup_and_write_json_atomic(
    path: &std::path::Path,
    root: &serde_json::Map<String, serde_json::Value>,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let backup_path = if path.is_file() {
        let mut bak = path.as_os_str().to_os_string();
        bak.push(".bak");
        let bak = std::path::PathBuf::from(bak);
        std::fs::copy(path, &bak)?;
        Some(bak)
    } else {
        None
    };
    let serialized = format!(
        "{}\n",
        serde_json::to_string_pretty(&serde_json::Value::Object(root.clone()))?
    );
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let tmp = parent.join(format!(".{file_name}.meh-tmp-{}", std::process::id()));
    std::fs::write(&tmp, serialized)?;
    std::fs::rename(&tmp, path)?;
    Ok(backup_path)
}

/// Automatically merge the Meow Harness ACP entry into `settings_path`, creating a `.bak` backup
/// of any existing file and preserving all other keys and providers untouched.
pub fn install_acp_client_config(
    target: AcpClientTarget,
    settings_path: &std::path::Path,
    binary: &std::path::Path,
) -> anyhow::Result<AcpInstallOutcome> {
    let mut root = read_json_object_or_empty(settings_path)?;
    if target == AcpClientTarget::OpenCode && !settings_path.exists() {
        root.insert(
            "$schema".into(),
            serde_json::Value::String("https://opencode.ai/config.json".into()),
        );
    }
    let updated = match target {
        AcpClientTarget::T3Code => {
            let entry = root
                .entry("providerInstances".to_string())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            let instances = entry.as_object_mut().ok_or_else(|| {
                anyhow::anyhow!(
                    "{}: `providerInstances` is not a JSON object",
                    settings_path.display()
                )
            })?;
            instances
                .insert("meh".to_string(), t3_code_provider_instance_value(binary))
                .is_some()
        }
        AcpClientTarget::Zed => {
            let entry = root
                .entry("agent_servers".to_string())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            let servers = entry.as_object_mut().ok_or_else(|| {
                anyhow::anyhow!(
                    "{}: `agent_servers` is not a JSON object",
                    settings_path.display()
                )
            })?;
            servers
                .insert("Meow Harness".to_string(), zed_agent_server_value(binary))
                .is_some()
        }
        AcpClientTarget::OpenCode => {
            let entry = root
                .entry("mcp")
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            let servers = entry.as_object_mut().ok_or_else(|| {
                anyhow::anyhow!("{}: `mcp` is not a JSON object", settings_path.display())
            })?;
            servers.insert("meow-harness".into(), serde_json::json!({"type":"local","command":[binary.to_string_lossy(),"mcp","serve"],"enabled":true})).is_some()
        }
    };
    let backup_path = backup_and_write_json_atomic(settings_path, &root)?;
    Ok(AcpInstallOutcome {
        target,
        settings_path: settings_path.to_path_buf(),
        backup_path,
        command_path: binary.to_path_buf(),
        updated,
    })
}

/// Remove only the Meow Harness ACP entry from `settings_path`, creating a `.bak` backup first.
/// Returns `Ok(true)` if an entry was removed, `Ok(false)` if none was present.
pub fn remove_acp_client_config(
    target: AcpClientTarget,
    settings_path: &std::path::Path,
) -> anyhow::Result<bool> {
    if !settings_path.is_file() {
        return Ok(false);
    }
    let mut root = read_json_object_or_empty(settings_path)?;
    let removed = match target {
        AcpClientTarget::T3Code => root
            .get_mut("providerInstances")
            .and_then(|v| v.as_object_mut())
            .and_then(|instances| instances.remove("meh"))
            .is_some(),
        AcpClientTarget::Zed => root
            .get_mut("agent_servers")
            .and_then(|v| v.as_object_mut())
            .and_then(|servers| servers.remove("Meow Harness"))
            .is_some(),
        AcpClientTarget::OpenCode => root
            .get_mut("mcp")
            .and_then(|v| v.as_object_mut())
            .and_then(|servers| servers.remove("meow-harness"))
            .is_some(),
    };
    if !removed {
        return Ok(false);
    }
    backup_and_write_json_atomic(settings_path, &root)?;
    Ok(true)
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
