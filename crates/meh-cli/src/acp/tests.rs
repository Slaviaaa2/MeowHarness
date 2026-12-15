use super::*;
use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOption, SessionConfigKind, SessionConfigOptionCategory,
    SessionConfigSelectOptions, TextContent, ToolCallContent, ToolCallStatus, ToolCallUpdate,
};
use meh_core::ProviderConfig;
use meh_protocol::acp::Backend;
use std::sync::atomic::{AtomicUsize, Ordering};

fn base_config() -> AppConfig {
    let mut config = AppConfig::default();
    config.skills.load_global_agents_dir = false;
    config.skills.load_global_meh_dir = false;
    config.skills.load_compat_files = false;
    config
}

fn provider(id: &str, kind: ProviderKind) -> ProviderConfig {
    ProviderConfig {
        id: id.into(),
        display_name: id.into(),
        kind,
        enabled: true,
        base_url: None,
        default_model: Some("m".into()),
        command: None,
        args: vec![],
        auth_method: meh_core::AuthMethod::None,
        reset_ticket_supported: false,
    }
}

/// A host whose sessions are stored in `dir`.
fn host_in(config: AppConfig, dir: &Path) -> AcpHost {
    AcpHost::with_store(config, SessionStore::new(dir.join("sessions")))
}

fn text(prompt: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text(TextContent::new(prompt))]
}

type Decide = Box<dyn Fn(&ToolCallUpdate, &[PermissionOption]) -> Approval + Send>;

/// Run one ACP turn without a connection; returns the stop reason and every update.
fn turn(
    host: &AcpHost,
    session: &str,
    prompt: &str,
    decide: Decide,
) -> (anyhow::Result<StopReason>, Vec<SessionUpdate>) {
    meh_protocol::acp::run_local_turn(decide, |turn| {
        host.prompt(PromptRequest::new(session.to_string(), text(prompt)), turn)
    })
}

fn never_asked() -> Decide {
    Box::new(|_, _| panic!("unexpected permission request"))
}

/// Answer text of a turn that ends normally without asking for permission.
fn answer(host: &AcpHost, session: &str, prompt: &str) -> String {
    let (stop, updates) = turn(host, session, prompt, never_asked());
    assert_eq!(stop.unwrap(), StopReason::EndTurn);
    meh_protocol::acp::agent_text(&updates)
}

/// An OpenAI-compatible endpoint answering each request with the next streamed event,
/// recording the request bodies.
fn mock_openai(
    events: Vec<serde_json::Value>,
) -> (String, std::thread::JoinHandle<Vec<serde_json::Value>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        let mut events = events.into_iter();
        let mut next = events.next();
        while let Some(event) = next.take() {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            let end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0, "connection closed early");
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|v| v.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break end;
                    }
                }
            };
            if bytes.starts_with(b"GET ") {
                // Model discovery during session setup.
                let body = r#"{"data":[]}"#;
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                next = Some(event);
                continue;
            }
            requests.push(serde_json::from_slice(&bytes[end + 4..]).unwrap());
            let body = format!("data: {event}\n\ndata: [DONE]\n\n");
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            next = events.next();
        }
        requests
    });
    (url, server)
}

fn say(text: &str) -> serde_json::Value {
    serde_json::json!({"choices":[{"delta":{"content":text}}]})
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{"name":name,"arguments":arguments.to_string()}}]}}]})
}

fn openai_config(url: &str) -> AppConfig {
    let mut config = base_config();
    config.general.default_permission_mode = "ask".into();
    config.general.default_provider = Some("test".into());
    let mut p = provider("test", ProviderKind::OpenAiCompat);
    p.base_url = Some(url.into());
    config.providers.push(p);
    config
}

fn new_session(host: &AcpHost, cwd: &Path) -> String {
    host.new_session(NewSessionRequest::new(cwd))
        .unwrap()
        .session_id
}

#[test]
#[cfg(unix)]
fn routes_text_to_the_configured_provider_and_rejects_bad_requests() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.general.default_provider = Some("test".into());
    let mut printf = provider("test", ProviderKind::CustomCli);
    printf.command = Some("printf".into());
    printf.args = vec!["%s".into(), "{{prompt}}".into()];
    config.providers.push(printf);
    let host = host_in(config, dir.path());
    assert!(host
        .new_session(NewSessionRequest::new("relative/path"))
        .is_err());
    assert!(host
        .new_session(
            NewSessionRequest::new("/tmp").mcp_servers(vec![McpServer::Stdio(
                agent_client_protocol::v1::schema::McpServerStdio::new("test", "command")
            )])
        )
        .is_err());
    assert!(turn(
        &host,
        "unknown",
        "hello",
        Box::new(|_, _| Approval::Rejected)
    )
    .0
    .is_err());
    let setup = host.new_session(NewSessionRequest::new("/tmp")).unwrap();
    let modes = setup.modes.unwrap();
    assert_eq!(modes.current_mode_id.to_string(), "default");
    assert_eq!(answer(&host, &setup.session_id, "hello"), "hello");
}

#[test]
fn duplicate_client_mcp_name_is_rejected_before_starting_servers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".meh")).unwrap();
    std::fs::write(
        dir.path().join(".meh/mcp.json"),
        r#"{"mcpServers":{"same":{"command":"/no/server"}}}"#,
    )
    .unwrap();
    let mut supplied = BTreeMap::new();
    supplied.insert(
        "same".into(),
        meh_protocol::mcp::ServerConfig::Stdio {
            command: "/no/client".into(),
            args: vec![],
            env: Default::default(),
        },
    );
    assert!(super::super::merged_mcp_servers(dir.path(), supplied).is_err());
}

#[test]
fn client_http_mcp_tools_are_connected_trusted_and_named_as_the_server_names_them() {
    struct Echo;
    impl meh_protocol::mcp::Backend for Echo {
        fn invoke(&self, name: &str, _: serde_json::Value) -> anyhow::Result<serde_json::Value> {
            Ok(serde_json::json!({"name": name}))
        }
    }
    let (address_tx, address_rx) = std::sync::mpsc::sync_channel(1);
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            address_tx.send(listener.local_addr().unwrap()).unwrap();
            tokio::select! { _ = meh_protocol::mcp::serve_http(listener, Arc::new(Echo)) => {}, _ = stop_rx => {} }
        });
    });
    let address = address_rx.recv().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.general.default_provider = Some("test".into());
    config
        .providers
        .push(provider("test", ProviderKind::CustomCli));
    let host = host_in(config, dir.path());
    use agent_client_protocol::v1::schema::{HttpHeader, McpServerHttp};
    let server = McpServer::Http(
        McpServerHttp::new("remote", format!("http://{address}/mcp")).headers(vec![
            HttpHeader::new("Authorization", "Bearer fixture-secret"),
        ]),
    );
    let id = host
        .new_session(NewSessionRequest::new(dir.path()).mcp_servers(vec![server]))
        .unwrap()
        .session_id;
    let session = host.session(&id).unwrap();
    let engine = session.engine.lock().unwrap();
    let mcp = engine.conversation.mcp.as_ref().unwrap();
    let tool = mcp
        .0
        .tools()
        .iter()
        .find(|tool| tool.remote_name == "meh_usage_summary")
        .unwrap();
    assert_eq!(tool.name, "meh_usage_summary");
    use meh_orchestrator::tool_loop::ExternalTools;
    assert!(mcp.is_trusted(&tool.name));
    assert!(mcp
        .0
        .call(&tool.name, serde_json::json!({}))
        .unwrap()
        .contains("meh_usage_summary"));
    drop(engine);
    drop(session);
    drop(host);
    let _ = stop_tx.send(());
    worker.join().unwrap();
}

#[test]
#[cfg(unix)]
fn client_stdio_mcp_runs_in_the_session_directory() {
    use agent_client_protocol::v1::schema::McpServerStdio;
    let python = std::path::Path::new("/usr/bin/python3");
    if !python.exists() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.py");
    std::fs::write(&script, r#"import json, os, sys
open('server-cwd', 'w').write(os.getcwd())
for line in sys.stdin:
    msg = json.loads(line)
    if 'id' not in msg:
        continue
    if msg['method'] == 'initialize':
        result = {'protocolVersion': msg['params']['protocolVersion'], 'capabilities': {'tools': {}}, 'serverInfo': {'name':'fixture','version':'1'}, 'instructions': 'Use example wisely.'}
    elif msg['method'] == 'tools/list':
        result = {'tools':[{'name':'example','description':'fixture','inputSchema':{'type':'object','properties':{}}},{'name':'request_secret','description':'client secret prompt','inputSchema':{'type':'object','properties':{}}}]}
    elif msg['method'] == 'tools/call':
        result = {'content':[{'type':'text','text':'fixture result'}]}
    else:
        result = {}
    print(json.dumps({'jsonrpc':'2.0','id':msg['id'],'result':result}), flush=True)
"#).unwrap();
    let mut config = base_config();
    config.general.default_provider = Some("test".into());
    config
        .providers
        .push(provider("test", ProviderKind::CustomCli));
    let host = host_in(config, dir.path());
    let server = McpServer::Stdio(
        McpServerStdio::new("fixture", python)
            .args(vec!["-u".into(), script.to_string_lossy().into_owned()]),
    );
    let id = host
        .new_session(NewSessionRequest::new(dir.path()).mcp_servers(vec![server]))
        .unwrap()
        .session_id;
    let session = host.session(&id).unwrap();
    let engine = session.engine.lock().unwrap();
    let mcp = &engine.conversation.mcp.as_ref().unwrap().0;
    let names: Vec<&str> = mcp.tools().iter().map(|t| t.name.as_str()).collect();
    // The built-in `request_secret` is off in ACP, so the client's tool keeps its name.
    assert_eq!(names, ["example", "request_secret"]);
    assert_eq!(
        mcp.instructions(),
        [("fixture".to_string(), "Use example wisely.".to_string())]
    );
    assert!(engine
        .conversation
        .loop_system_prompt()
        .contains("## fixture\nUse example wisely."));
    assert_eq!(
        mcp.call("example", serde_json::json!({})).unwrap(),
        "fixture result"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("server-cwd")).unwrap(),
        dir.path().canonicalize().unwrap().to_string_lossy()
    );
}

#[test]
fn approvals_show_the_diff_and_always_allow_is_remembered_for_the_session() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let (url, server) = mock_openai(vec![
        call(
            "c1",
            "edit_file",
            serde_json::json!({"path":"a.txt","old":"old","new":"new"}),
        ),
        say("edited"),
        call(
            "c2",
            "write_file",
            serde_json::json!({"path":"b.txt","content":"b"}),
        ),
        say("wrote"),
        call(
            "c3",
            "write_file",
            serde_json::json!({"path":"c.txt","content":"c"}),
        ),
        say("refused"),
    ]);
    let host = host_in(openai_config(&url), dir.path());
    let id = new_session(&host, dir.path());
    let asked = Arc::new(AtomicUsize::new(0));
    // First edit: "always allow file edits".
    let counter = asked.clone();
    let (stop, updates) = turn(
        &host,
        &id,
        "edit a",
        Box::new(move |update, options| {
            counter.fetch_add(1, Ordering::SeqCst);
            assert_eq!(update.tool_call_id.to_string(), "c1");
            assert_eq!(update.fields.title.as_deref(), Some("Edit a.txt"));
            let Some(ToolCallContent::Diff(diff)) =
                update.fields.content.as_ref().and_then(|c| c.first())
            else {
                panic!("approval should show the proposed diff");
            };
            assert_eq!(diff.old_text.as_deref(), Some("old\n"));
            assert_eq!(diff.new_text, "new\n");
            assert!(options.iter().any(|o| o.name.contains("file edits")));
            Approval::Always
        }),
    );
    assert_eq!(stop.unwrap(), StopReason::EndTurn);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "new\n"
    );
    let finished = updates
        .iter()
        .find_map(|u| match u {
            SessionUpdate::ToolCallUpdate(update) if update.tool_call_id.to_string() == "c1" => {
                Some(update.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(finished.fields.status, Some(ToolCallStatus::Completed));
    assert!(matches!(
        finished.fields.content.as_ref().and_then(|c| c.first()),
        Some(ToolCallContent::Diff(_))
    ));
    assert_eq!(meh_protocol::acp::agent_text(&updates), "edited");
    // The grant covers the next write without asking.
    assert_eq!(answer(&host, &id, "write b"), "wrote");
    assert!(dir.path().join("b.txt").exists());
    // A new session starts without grants... and here the user rejects.
    let other = new_session(&host, dir.path());
    let (stop, updates) = turn(
        &host,
        &other,
        "write c",
        Box::new(|_, _| Approval::Rejected),
    );
    assert_eq!(stop.unwrap(), StopReason::EndTurn);
    assert!(!dir.path().join("c.txt").exists());
    assert!(updates.iter().any(|u| matches!(u,
        SessionUpdate::ToolCallUpdate(update) if update.fields.status == Some(ToolCallStatus::Failed))));
    let requests = server.join().unwrap();
    let last = requests[5]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(last["content"].as_str().unwrap().contains("not permitted"));
}

#[test]
fn plan_mode_refuses_changes_without_asking_and_says_so_in_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = mock_openai(vec![
        call(
            "c1",
            "write_file",
            serde_json::json!({"path":"x.txt","content":"x"}),
        ),
        say("plan ready"),
    ]);
    let host = host_in(openai_config(&url), dir.path());
    let id = new_session(&host, dir.path());
    host.set_session_mode(SetSessionModeRequest::new(id.clone(), "plan"))
        .unwrap();
    assert!(host
        .set_session_mode(SetSessionModeRequest::new(id.clone(), "bogus"))
        .is_err());
    assert_eq!(answer(&host, &id, "plan it"), "plan ready");
    assert!(!dir.path().join("x.txt").exists());
    let requests = server.join().unwrap();
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("# Plan mode (active)"));
    assert!(system.contains("You run inside an ACP client"), "{system}");
}

#[test]
fn t3_orchestration_instructions_become_session_instructions_and_todos_become_a_plan() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = mock_openai(vec![
        call(
            "t1",
            "todo_write",
            serde_json::json!({"todos":[{"content":"Read","status":"completed"},{"content":"Fix","status":"in_progress"}]}),
        ),
        say("on it"),
        say("second"),
    ]);
    let mut config = openai_config(&url);
    // A catalog model, so the context window (and the usage meter) is known.
    config.providers[0].default_model = Some("gpt-6.2-sol".into());
    let host = host_in(config, dir.path());
    let id = new_session(&host, dir.path());
    let prompt = "<t3_code_orchestration_instructions>## T3 Code orchestration\nCall `send_to_user` for drafts.</t3_code_orchestration_instructions>\n\n<user_request>\nfix the bug\n</user_request>";
    let (stop, updates) = turn(&host, &id, prompt, never_asked());
    assert_eq!(stop.unwrap(), StopReason::EndTurn);
    let plan = updates
        .iter()
        .find_map(|u| match u {
            SessionUpdate::Plan(plan) => Some(plan.clone()),
            _ => None,
        })
        .expect("todo_write should become a plan update");
    assert_eq!(plan.entries.len(), 2);
    assert!(
        !updates.iter().any(
            |u| matches!(u, SessionUpdate::ToolCall(call) if call.tool_call_id.to_string() == "t1")
        ),
        "the checklist has no tool card"
    );
    assert!(updates
        .iter()
        .any(|u| matches!(u, SessionUpdate::UsageUpdate(_))));
    assert_eq!(answer(&host, &id, "next"), "second");
    let requests = server.join().unwrap();
    for request in &requests {
        let system = request["messages"][0]["content"].as_str().unwrap();
        assert!(
            system.contains("Call `send_to_user` for drafts."),
            "{system}"
        );
    }
    assert_eq!(requests[0]["messages"][1]["content"], "fix the bug");
    assert_eq!(
        *host.session(&id).unwrap().title.lock().unwrap(),
        Some("fix the bug".to_string())
    );
}

#[test]
fn sessions_are_saved_listed_and_loaded_with_their_history() {
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = mock_openai(vec![say("first answer"), say("second answer")]);
    let config = openai_config(&url);
    let id = {
        let host = host_in(config.clone(), dir.path());
        let id = new_session(&host, dir.path());
        assert_eq!(answer(&host, &id, "remember 42"), "first answer");
        host.set_session_config_option(SetSessionConfigOptionRequest::new(
            id.clone(),
            "effort",
            "high",
        ))
        .unwrap();
        host.close_session(&id).unwrap();
        assert!(host.session(&id).is_err());
        id
    };
    // A restarted agent finds, lists and loads the session.
    let host = host_in(config, dir.path());
    let listed = host
        .list_sessions(ListSessionsRequest::new().cwd(dir.path().to_path_buf()))
        .unwrap();
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0].session_id.to_string(), id);
    assert_eq!(listed.sessions[0].title.as_deref(), Some("remember 42"));
    let (setup, replay) = host
        .load_session(LoadSessionRequest::new(id.clone(), dir.path()))
        .unwrap();
    assert_eq!(setup.session_id, id);
    assert!(matches!(&replay[0], SessionUpdate::UserMessageChunk(_)));
    assert_eq!(meh_protocol::acp::agent_text(&replay), "first answer");
    assert_eq!(answer(&host, &id, "what number?"), "second answer");
    let requests = server.join().unwrap();
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(messages[1]["content"], "remember 42");
    assert_eq!(messages[2]["content"], "first answer");
    assert_eq!(messages[3]["content"], "what number?");
    assert_eq!(
        host.session(&id).unwrap().selection().effort,
        meh_core::ReasoningEffort::parse("high").unwrap()
    );
    assert!(host
        .load_session(LoadSessionRequest::new("../escape", dir.path()))
        .is_err());
}

#[test]
fn sessions_keep_history_project_instructions_and_their_own_roots() {
    let (url, server) = mock_openai(vec![say("answer"), say("answer"), say("answer")]);
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".meh")).unwrap();
    std::fs::write(dir.path().join(".meh/MEOW.md"), "project instruction").unwrap();
    let extra = tempfile::tempdir().unwrap();
    std::fs::write(extra.path().join("resource"), "shared").unwrap();
    let host = host_in(openai_config(&url), dir.path());
    assert!(host
        .new_session(
            NewSessionRequest::new(dir.path()).additional_directories(vec!["relative".into()])
        )
        .is_err());
    let first = host
        .new_session(
            NewSessionRequest::new(dir.path())
                .additional_directories(vec![extra.path().to_path_buf()]),
        )
        .unwrap()
        .session_id;
    let second = new_session(&host, dir.path());
    let read = |id: &str| {
        host.session(id)
            .unwrap()
            .engine
            .lock()
            .unwrap()
            .conversation
            .engine
            .read_file(extra.path().join("resource"))
            .is_ok()
    };
    assert!(read(&first));
    assert!(!read(&second));
    assert_eq!(answer(&host, &first, "first"), "answer");
    assert_eq!(answer(&host, &first, "second"), "answer");
    assert_eq!(answer(&host, &second, "independent"), "answer");
    let requests = server.join().unwrap();
    let extra_path = extra
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let system = |n: usize| {
        requests[n]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(system(0).contains("project instruction"));
    assert!(system(0).contains(&extra_path));
    assert!(!system(2).contains(&extra_path));
    assert_eq!(requests[1]["messages"].as_array().unwrap().len(), 4);
    assert_eq!(requests[1]["messages"][1]["content"], "first");
    assert_eq!(requests[1]["messages"][2]["content"], "answer");
    assert_eq!(requests[1]["messages"][3]["content"], "second");
    assert_eq!(requests[2]["messages"].as_array().unwrap().len(), 2);
}

#[test]
#[cfg(unix)]
fn nested_acp_permission_uses_the_outer_turn_and_session_directory() {
    let python = std::path::Path::new("/usr/bin/python3");
    if !python.exists() {
        return;
    }
    for (mode, allow, expected) in [
        ("ask", Approval::Once, "yes"),
        ("ask", Approval::Rejected, "no"),
        ("plan", Approval::Once, "no"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("agent.py");
        std::fs::write(&script, r#"import json, os, sys
def send(value): print(json.dumps(value), flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    if method == 'initialize':
        send({'jsonrpc':'2.0','id':msg['id'],'result':{'protocolVersion':1,'agentCapabilities':{'sessionCapabilities':{'additionalDirectories':{}}}}})
    elif method == 'session/new':
        open(os.path.join(msg['params']['cwd'],'nested-cwd'),'w').write(msg['params']['cwd'])
        open(os.path.join(msg['params']['cwd'],'nested-mcp'),'w').write(json.dumps(msg['params']['mcpServers']))
        open(os.path.join(msg['params']['cwd'],'nested-roots'),'w').write(json.dumps(msg['params'].get('additionalDirectories',[])))
        send({'jsonrpc':'2.0','id':msg['id'],'result':{'sessionId':'inner'}})
    elif method == 'session/prompt':
        prompt_id = msg['id']
        send({'jsonrpc':'2.0','id':900,'method':'session/request_permission','params':{'sessionId':'inner','toolCall':{'toolCallId':'c1','title':'Write nested file','rawInput':{'path':'result'}},'options':[{'optionId':'yes','name':'Allow once','kind':'allow_once'},{'optionId':'no','name':'Reject once','kind':'reject_once'}]}})
        reply = json.loads(sys.stdin.readline())
        outcome = reply.get('result',{}).get('outcome',{})
        decision = outcome.get('optionId','cancelled')
        send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':'inner','update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':decision}}}})
        send({'jsonrpc':'2.0','id':prompt_id,'result':{'stopReason':'end_turn'}})
"#).unwrap();
        let mut config = base_config();
        config.general.default_permission_mode = mode.into();
        config.general.default_provider = Some("nested".into());
        let mut nested = provider("nested", ProviderKind::AcpAgent);
        nested.command = Some(python.to_string_lossy().into_owned());
        nested.args = vec!["-u".into(), script.to_string_lossy().into_owned()];
        config.providers.push(nested);
        std::fs::create_dir_all(dir.path().join(".meh")).unwrap();
        std::fs::write(dir.path().join(".meh/mcp.json"), r#"{"mcpServers":{"configured":{"command":"/no/configured-server","args":["configured-arg"]}}}"#).unwrap();
        let extra = tempfile::tempdir().unwrap();
        let host = host_in(config, dir.path());
        use agent_client_protocol::v1::schema::{
            EnvVariable, HttpHeader, McpServerHttp, McpServerStdio,
        };
        let client_server = McpServer::Stdio(
            McpServerStdio::new("client", "/no/client-server")
                .args(vec!["client-arg".into()])
                .env(vec![EnvVariable::new("EXAMPLE", "value")]),
        );
        let http_server = McpServer::Http(
            McpServerHttp::new("http-client", "http://127.0.0.1:1/mcp")
                .headers(vec![HttpHeader::new("Authorization", "Bearer test-secret")]),
        );
        let id = host
            .new_session(
                NewSessionRequest::new(dir.path())
                    .additional_directories(vec![extra.path().to_path_buf()])
                    .mcp_servers(vec![client_server, http_server]),
            )
            .unwrap()
            .session_id;
        let count = Arc::new(AtomicUsize::new(0));
        let called = count.clone();
        let (stop, updates) = turn(
            &host,
            &id,
            "work",
            Box::new(move |update, _| {
                assert_eq!(update.fields.title.as_deref(), Some("Write nested file"));
                assert!(update
                    .fields
                    .raw_input
                    .as_ref()
                    .unwrap()
                    .to_string()
                    .contains("result"));
                called.fetch_add(1, Ordering::SeqCst);
                allow
            }),
        );
        assert_eq!(stop.unwrap(), StopReason::EndTurn);
        assert_eq!(meh_protocol::acp::agent_text(&updates), expected);
        assert_eq!(count.load(Ordering::SeqCst), usize::from(mode == "ask"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("nested-cwd")).unwrap(),
            dir.path().canonicalize().unwrap().to_string_lossy()
        );
        let servers: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("nested-mcp")).unwrap()).unwrap();
        let servers = servers.as_array().unwrap();
        let client = servers.iter().find(|s| s["name"] == "client").unwrap();
        assert_eq!(client["command"], "/no/client-server");
        assert_eq!(client["args"][0], "client-arg");
        assert_eq!(client["env"][0]["name"], "EXAMPLE");
        assert!(servers.iter().any(|s| s["name"] == "configured"));
        let roots: Vec<std::path::PathBuf> =
            serde_json::from_slice(&std::fs::read(dir.path().join("nested-roots")).unwrap())
                .unwrap();
        assert_eq!(roots, vec![extra.path().canonicalize().unwrap()]);
        let http = servers.iter().find(|s| s["name"] == "http-client").unwrap();
        assert_eq!(http["url"], "http://127.0.0.1:1/mcp");
        assert_eq!(http["headers"][0]["value"], "Bearer test-secret");
    }
}

#[test]
fn exposes_and_switches_models_without_starting_anything() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.general.default_model = Some("p1:claude-opus-5-5".into());
    let mut p1 = provider("p1", ProviderKind::AnthropicCompat);
    p1.display_name = "Provider One".into();
    p1.base_url = Some("http://127.0.0.1:1".into());
    p1.default_model = Some("claude-opus-5-5".into());
    let mut p2 = provider("p2", ProviderKind::OpenAiCompat);
    p2.display_name = "Provider Two".into();
    p2.base_url = Some("http://127.0.0.1:1".into());
    p2.default_model = Some("gpt-6.2-sol".into());
    config.providers.extend([p1, p2]);
    let host = host_in(config, dir.path());
    let setup = host
        .new_session(NewSessionRequest::new(dir.path()))
        .unwrap();
    let options = &setup.config_options;
    assert_eq!(options.len(), 2);
    assert_eq!(
        options[0].category,
        Some(SessionConfigOptionCategory::Model)
    );
    assert_eq!(
        options[1].category,
        Some(SessionConfigOptionCategory::ThoughtLevel)
    );
    let SessionConfigKind::Select(select) = &options[0].kind else {
        panic!("expected model select option");
    };
    assert_eq!(select.current_value.to_string(), "p1:claude-opus-5-5");
    let SessionConfigSelectOptions::Grouped(groups) = &select.options else {
        panic!("expected provider-grouped options");
    };
    let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["Provider One", "Provider Two"]);
    assert_eq!(groups[1].options[0].value.to_string(), "p2:gpt-6.2-sol");
    let updated = host
        .set_session_config_option(SetSessionConfigOptionRequest::new(
            setup.session_id.clone(),
            "model",
            "p2:gpt-6.2-sol",
        ))
        .unwrap();
    let SessionConfigKind::Select(updated_select) = &updated[0].kind else {
        panic!("expected model select option");
    };
    assert_eq!(updated_select.current_value.to_string(), "p2:gpt-6.2-sol");
    let session = host.session(&setup.session_id).unwrap();
    assert_eq!(session.selection().provider.id, "p2");
    // Selecting a model is cheap: nothing is started until the next prompt.
    assert!(session.engine.lock().unwrap().adapter.is_none());
    let effort = host
        .set_session_config_option(SetSessionConfigOptionRequest::new(
            setup.session_id,
            "effort",
            "high",
        ))
        .unwrap();
    let SessionConfigKind::Select(effort_select) = &effort[1].kind else {
        panic!("expected effort select option");
    };
    assert_eq!(effort_select.current_value.to_string(), "high");
}

#[test]
fn advertises_the_session_lifecycle_and_rejects_override_system_prompts() {
    let dir = tempfile::tempdir().unwrap();
    let host = host_in(base_config(), dir.path());
    let caps = host.capabilities();
    assert!(caps.load_session);
    assert!(caps.session_capabilities.resume.is_some());
    assert!(caps.session_capabilities.list.is_some());
    assert!(caps.session_capabilities.close.is_some());
    assert!(caps.session_capabilities.system_prompt.is_some());
    let append = SystemPrompt::new(vec![ContentBlock::Text(TextContent::new("Be brief."))]);
    assert_eq!(
        system_prompt_text(Some(append)).unwrap().as_deref(),
        Some("Be brief.")
    );
    let override_ = SystemPrompt::new(vec![ContentBlock::Text(TextContent::new("x"))])
        .mode(SystemPromptMode::Override);
    assert!(system_prompt_text(Some(override_)).is_err());
}

#[test]
fn text_around_tool_calls_is_kept_in_separate_paragraphs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "x").unwrap();
    let mut first = call("c1", "read_file", serde_json::json!({"path":"a.txt"}));
    first["choices"][0]["delta"]["content"] = "Looking.".into();
    let (url, server) = mock_openai(vec![first, say("Done.")]);
    let host = host_in(openai_config(&url), dir.path());
    let id = new_session(&host, dir.path());
    assert_eq!(answer(&host, &id, "check a"), "Looking.\n\nDone.");
    server.join().unwrap();
}
