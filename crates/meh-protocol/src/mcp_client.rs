//! Long-lived synchronous bridge to MCP servers: tool discovery under model-facing names,
//! server instructions, per-server failure isolation, and cancellable calls.
use crate::mcp::{connect_in_directory, ServerConfig};
use anyhow::{anyhow, bail, Result};
use rmcp::{
    model::{CallToolRequestParams, CallToolResult, ContentBlock, ResourceContents},
    service::{Peer, RoleClient, RunningService},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{atomic::AtomicBool, mpsc},
    thread,
    time::Duration,
};

/// Connecting and listing tools of one server may take this long before it is skipped.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for one tool call. Orchestration tools (waiting on another agent) are slow.
const CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Tool output returned to the model is capped at this many bytes.
const OUTPUT_LIMIT: usize = 64 * 1024;
/// Model APIs accept tool names matching `^[a-zA-Z0-9_-]{1,64}$`.
const MAX_TOOL_NAME: usize = 64;

/// A tool offered by a connected server.
#[derive(Debug, Clone)]
pub struct Tool {
    /// Name exposed to the model: the server's own name when it is a valid identifier that
    /// no other server or reserved name uses, otherwise `mcp__<server>__<tool>`.
    pub name: String,
    /// Configured server name.
    pub server: String,
    /// Name the server knows the tool by.
    pub remote_name: String,
    pub description: String,
    pub input_schema: Value,
}

struct Call {
    name: String,
    args: Value,
    reply: mpsc::Sender<Result<(String, bool)>>,
}

pub struct Clients {
    tx: tokio::sync::mpsc::UnboundedSender<Call>,
    tools: Vec<Tool>,
    instructions: Vec<(String, String)>,
    failures: Vec<(String, String)>,
    worker: Option<thread::JoinHandle<()>>,
}

/// What one server contributed during setup.
struct Connected {
    server: String,
    service: RunningService<RoleClient, ()>,
    tools: Vec<rmcp::model::Tool>,
    instructions: Option<String>,
}

impl Clients {
    pub fn start(config: BTreeMap<String, ServerConfig>) -> Result<Self> {
        Self::start_in_directory(config, None, &[])
    }

    /// Connect every server (stdio servers start in `cwd`). A server that fails is skipped
    /// and reported by [`Clients::failures`]; `reserved` names (built-in tools) are never
    /// reused for MCP tools.
    pub fn start_in_directory(
        config: BTreeMap<String, ServerConfig>,
        cwd: Option<std::path::PathBuf>,
        reserved: &[String],
    ) -> Result<Self> {
        let reserved: HashSet<String> = reserved.iter().cloned().collect();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Call>();
        let (init_tx, init_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("meh-mcp-clients".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = init_tx.send(Err(anyhow!(error)));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let mut pending = tokio::task::JoinSet::new();
                    for (server, config) in config {
                        let cwd = cwd.clone();
                        pending.spawn(async move {
                            let connected = tokio::time::timeout(CONNECT_TIMEOUT, async {
                                let service = connect_in_directory(&config, cwd.as_deref()).await?;
                                let tools = service.list_all_tools().await?;
                                let instructions = service
                                    .peer_info()
                                    .and_then(|info| info.instructions.clone())
                                    .filter(|text| !text.trim().is_empty());
                                anyhow::Ok((service, tools, instructions))
                            })
                            .await;
                            match connected {
                                Ok(Ok((service, tools, instructions))) => Ok(Connected {
                                    server,
                                    service,
                                    tools,
                                    instructions,
                                }),
                                Ok(Err(error)) => Err((server, format!("{error:#}"))),
                                Err(_) => Err((server, "connection timed out".to_string())),
                            }
                        });
                    }
                    let mut connected = Vec::new();
                    let mut failures = Vec::new();
                    while let Some(joined) = pending.join_next().await {
                        match joined {
                            Ok(Ok(server)) => connected.push(server),
                            Ok(Err(failure)) => failures.push(failure),
                            Err(error) => failures.push(("<unknown>".into(), error.to_string())),
                        }
                    }
                    connected.sort_by(|a, b| a.server.cmp(&b.server));
                    failures.sort();
                    let (tools, routes) = expose_tools(&connected, &reserved);
                    let instructions = connected
                        .iter()
                        .filter_map(|c| Some((c.server.clone(), c.instructions.clone()?)))
                        .collect::<Vec<_>>();
                    let peers: Vec<Peer<RoleClient>> =
                        connected.iter().map(|c| c.service.peer().clone()).collect();
                    if init_tx.send(Ok((tools, instructions, failures))).is_err() {
                        return;
                    }
                    while let Some(call) = rx.recv().await {
                        let route = routes.get(&call.name).cloned();
                        let peers = peers.clone();
                        tokio::spawn(async move {
                            let result = async {
                                let (index, remote) =
                                    route.ok_or_else(|| anyhow!("unknown MCP tool"))?;
                                let object = call
                                    .args
                                    .as_object()
                                    .cloned()
                                    .ok_or_else(|| anyhow!("MCP arguments must be an object"))?;
                                let params =
                                    CallToolRequestParams::new(remote).with_arguments(object);
                                let result =
                                    tokio::time::timeout(CALL_TIMEOUT, peers[index].call_tool(params))
                                        .await
                                        .map_err(|_| {
                                            anyhow!("MCP tool call timed out; the remote operation may still complete")
                                        })??;
                                Ok(render_result(result))
                            }
                            .await;
                            let _ = call.reply.send(result);
                        });
                    }
                    for server in connected {
                        let _ = server.service.cancel().await;
                    }
                });
            })?;
        let (tools, instructions, failures) = match init_rx.recv() {
            Ok(result) => result?,
            Err(_) => bail!("MCP client worker terminated during setup"),
        };
        Ok(Self {
            tx,
            tools,
            instructions,
            failures,
            worker: Some(worker),
        })
    }

    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    pub fn tool(&self, name: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    /// `(server, instructions)` that servers sent during initialization.
    pub fn instructions(&self) -> &[(String, String)] {
        &self.instructions
    }

    /// `(server, error)` for servers that could not be connected.
    pub fn failures(&self) -> &[(String, String)] {
        &self.failures
    }

    /// Call a tool by its exposed name. A result the server flags as an error is `Err`.
    pub fn call(&self, name: &str, args: Value) -> Result<String> {
        self.call_cancellable(name, args, None)
    }

    /// Like [`Clients::call`], but returns as soon as `cancel` is set; the remote call is
    /// abandoned and its late result discarded.
    pub fn call_cancellable(
        &self,
        name: &str,
        args: Value,
        cancel: Option<&AtomicBool>,
    ) -> Result<String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Call {
                name: name.into(),
                args,
                reply,
            })
            .map_err(|_| anyhow!("MCP client closed"))?;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(result) => {
                    let (text, is_error) = result?;
                    return if is_error {
                        Err(anyhow!(text))
                    } else {
                        Ok(text)
                    };
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                        bail!("cancelled by user");
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("MCP client closed"),
            }
        }
    }
}

impl Drop for Clients {
    fn drop(&mut self) {
        // Closing the only sender tells the worker to cancel connections before joining.
        let (replacement, _) = tokio::sync::mpsc::unbounded_channel();
        drop(std::mem::replace(&mut self.tx, replacement));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `mcp__<server>__<tool>` with invalid characters replaced, shortened to the API limit.
fn qualified_name(server: &str, tool: &str) -> String {
    let raw = format!("mcp__{server}__{tool}");
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_TOOL_NAME)
        .collect()
}

#[cfg(test)]
fn expose_names_for_test(
    servers: &[(String, Vec<rmcp::model::Tool>)],
    reserved: &HashSet<String>,
) -> Vec<String> {
    let mut names: Vec<String> = assign_names(
        servers
            .iter()
            .map(|(server, tools)| (server.as_str(), tools.as_slice())),
        reserved,
    )
    .into_iter()
    .map(|(name, ..)| name)
    .collect();
    names.sort();
    names
}

/// `(exposed name, server index, tool)` for every tool, in server then tool-name order.
fn assign_names<'a>(
    servers: impl Iterator<Item = (&'a str, &'a [rmcp::model::Tool])> + Clone,
    reserved: &HashSet<String>,
) -> Vec<(String, usize, &'a rmcp::model::Tool)> {
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for (_, tools) in servers.clone() {
        for tool in tools {
            *uses.entry(tool.name.as_ref()).or_default() += 1;
        }
    }
    let mut taken: HashSet<String> = reserved.clone();
    let mut named = Vec::new();
    for (index, (server, tools)) in servers.enumerate() {
        let mut listed: Vec<&rmcp::model::Tool> = tools.iter().collect();
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        for remote in listed {
            let remote_name = remote.name.as_ref();
            let bare_ok = valid_tool_name(remote_name)
                && uses.get(remote_name) == Some(&1)
                && !taken.contains(remote_name);
            let mut name = if bare_ok {
                remote_name.to_string()
            } else {
                qualified_name(server, remote_name)
            };
            if taken.contains(&name) {
                let base: String = name.chars().take(MAX_TOOL_NAME - 4).collect();
                name = (2..)
                    .map(|n| format!("{base}_{n}"))
                    .find(|candidate| !taken.contains(candidate))
                    .expect("an unused suffix exists");
            }
            taken.insert(name.clone());
            named.push((name, index, remote));
        }
    }
    named
}

/// Assign model-facing names and build the routing table `exposed name -> (server, tool)`.
fn expose_tools(
    connected: &[Connected],
    reserved: &HashSet<String>,
) -> (Vec<Tool>, HashMap<String, (usize, String)>) {
    let named = assign_names(
        connected
            .iter()
            .map(|c| (c.server.as_str(), c.tools.as_slice())),
        reserved,
    );
    let mut tools = Vec::new();
    let mut routes = HashMap::new();
    for (name, index, remote) in named {
        let server = &connected[index].server;
        let summary = remote
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("(no description)");
        tools.push(Tool {
            name: name.clone(),
            server: server.clone(),
            remote_name: remote.name.to_string(),
            description: format!("{summary}\n\n(MCP server `{server}`)"),
            input_schema: Value::Object((*remote.input_schema).clone()),
        });
        routes.insert(name, (index, remote.name.to_string()));
    }
    (tools, routes)
}

/// Flatten a tool result into the text a model reads, and whether it is an error.
fn render_result(result: CallToolResult) -> (String, bool) {
    let mut parts = Vec::new();
    for block in &result.content {
        match block {
            ContentBlock::Text(text) => parts.push(text.text.clone()),
            ContentBlock::Image(image) => {
                parts.push(format!("[image ({}) omitted]", image.mime_type))
            }
            ContentBlock::Audio(_) => parts.push("[audio omitted]".into()),
            ContentBlock::Resource(resource) => match &resource.resource {
                ResourceContents::TextResourceContents { uri, text, .. } => {
                    parts.push(format!("<resource uri=\"{uri}\">\n{text}\n</resource>"))
                }
                ResourceContents::BlobResourceContents { uri, .. } => {
                    parts.push(format!("[binary resource {uri} omitted]"))
                }
                _ => parts.push("[unsupported resource omitted]".into()),
            },
            ContentBlock::ResourceLink(link) => {
                parts.push(format!("[resource link: {} {}]", link.name, link.uri))
            }
            _ => parts.push("[unsupported content omitted]".into()),
        }
    }
    if parts.is_empty() {
        if let Some(structured) = &result.structured_content {
            parts.push(serde_json::to_string_pretty(structured).unwrap_or_default());
        }
    }
    let mut text = parts.join("\n");
    if text.trim().is_empty() {
        text = "(no output)".into();
    }
    if text.len() > OUTPUT_LIMIT {
        let mut end = OUTPUT_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n…[output truncated]");
    }
    (text, result.is_error == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Echo(AtomicUsize);
    impl crate::mcp::Backend for Echo {
        fn invoke(&self, name: &str, _: Value) -> Result<Value> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({"name":name}))
        }
    }
    fn tool(name: &str) -> rmcp::model::Tool {
        rmcp::model::Tool::new(
            name.to_string(),
            format!("does {name}"),
            Arc::new(serde_json::Map::new()),
        )
    }
    #[test]
    fn exposes_bare_names_unless_invalid_shared_or_reserved() {
        let names = |servers: Vec<(&str, Vec<&str>)>, reserved: &[&str]| {
            let connected: Vec<(String, Vec<rmcp::model::Tool>)> = servers
                .into_iter()
                .map(|(server, tools)| (server.to_string(), tools.into_iter().map(tool).collect()))
                .collect();
            let reserved: HashSet<String> = reserved.iter().map(|s| s.to_string()).collect();
            expose_names_for_test(&connected, &reserved)
        };
        assert_eq!(
            names(
                vec![("t3-code", vec!["send_to_user", "read_file", "bad name"])],
                &["read_file"]
            ),
            [
                "mcp__t3-code__bad_name",
                "mcp__t3-code__read_file",
                "send_to_user"
            ]
        );
        assert_eq!(
            names(vec![("a", vec!["search"]), ("b", vec!["search"])], &[]),
            ["mcp__a__search", "mcp__b__search"]
        );
    }
    #[test]
    fn renders_text_and_flags_errors() {
        let ok =
            CallToolResult::success(vec![ContentBlock::text("one"), ContentBlock::text("two")]);
        assert_eq!(render_result(ok), ("one\ntwo".to_string(), false));
        let failed = CallToolResult::error(vec![ContentBlock::text("boom")]);
        assert_eq!(render_result(failed), ("boom".to_string(), true));
        let empty = CallToolResult::success(vec![]);
        assert_eq!(render_result(empty).0, "(no output)");
    }
    #[test]
    fn http_session_headers_are_sent_without_debug_or_config_leaks() {
        use axum::{
            http::StatusCode,
            middleware::{self, Next},
            response::Response,
        };
        use rmcp::transport::streamable_http_server::{
            session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
        };
        async fn authorize(
            request: axum::extract::Request,
            next: Next,
        ) -> Result<Response, StatusCode> {
            if request
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                != Some("Bearer test-session-secret")
            {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(next.run(request).await)
        }
        let (addr_tx, addr_rx) = mpsc::sync_channel(1);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let server = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                addr_tx.send(listener.local_addr().unwrap()).unwrap();
                let backend: Arc<dyn crate::mcp::Backend> = Arc::new(Echo(AtomicUsize::new(0)));
                let service: StreamableHttpService<crate::mcp::Server, LocalSessionManager> =
                    StreamableHttpService::new(
                        move || Ok(crate::mcp::Server::new(backend.clone())),
                        Default::default(),
                        StreamableHttpServerConfig::default(),
                    );
                let router = axum::Router::new()
                    .nest_service("/mcp", service)
                    .layer(middleware::from_fn(authorize));
                tokio::select! { _ = axum::serve(listener, router) => {}, _ = stop_rx => {} }
            });
        });
        let address = addr_rx.recv().unwrap();
        let config = ServerConfig::http_with_headers(
            format!("http://{address}/mcp"),
            [("Authorization".into(), "Bearer test-session-secret".into())],
        )
        .unwrap();
        assert!(!format!("{config:?}").contains("test-session-secret"));
        assert!(serde_json::to_string(&config).is_err());
        let mut servers = BTreeMap::new();
        servers.insert("secured".into(), config);
        let clients = Clients::start(servers).unwrap();
        let tool = clients
            .tools()
            .iter()
            .find(|t| t.remote_name == "meh_usage_summary")
            .unwrap();
        assert!(clients
            .call(&tool.name, serde_json::json!({}))
            .unwrap()
            .contains("meh_usage_summary"));
        drop(clients);
        let _ = stop_tx.send(());
        server.join().unwrap();
        assert!(ServerConfig::http_with_headers(
            "https://example.com".into(),
            [
                ("Authorization".into(), "a".into()),
                ("authorization".into(), "b".into())
            ]
        )
        .is_err());
        assert!(ServerConfig::http_with_headers(
            "https://example.com".into(),
            [("host".into(), "elsewhere".into())]
        )
        .is_err());
        assert!(
            ServerConfig::http_with_headers("https://user:pass@example.com".into(), []).is_err()
        );
    }
    #[test]
    fn http_session_credentials_are_not_forwarded_through_redirects() {
        use std::io::{Read, Write};
        let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let redirect = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = redirect.local_addr().unwrap();
        let destination = target.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = redirect.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buffer = [0; 4096];
            let _ = stream.read(&mut buffer).unwrap();
            write!(stream, "HTTP/1.1 302 Found\r\nLocation: http://{destination}/mcp\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let config = ServerConfig::http_with_headers(
            format!("http://{source}/mcp"),
            [("Authorization".into(), "Bearer no-leak-test".into())],
        )
        .unwrap();
        let mut servers = BTreeMap::new();
        servers.insert("redirect".into(), config);
        // The failing server is skipped and reported without its credentials.
        let clients = Clients::start(servers).unwrap();
        assert!(clients.tools().is_empty());
        let [(name, error)] = clients.failures() else {
            panic!("expected one failure: {:?}", clients.failures());
        };
        assert_eq!(name, "redirect");
        assert!(!error.contains("no-leak-test"));
        drop(clients);
        server.join().unwrap();
        assert_eq!(
            target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    #[test]
    fn discovers_calls_and_closes_live_http_server() {
        let backend = Arc::new(Echo(AtomicUsize::new(0)));
        let backend2 = backend.clone();
        let (addr_tx, addr_rx) = mpsc::sync_channel(1);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let server = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                addr_tx.send(listener.local_addr().unwrap()).unwrap();
                tokio::select! { _ = crate::mcp::serve_http(listener, backend2) => {}, _ = stop_rx => {} }
            });
        });
        let address = addr_rx.recv().unwrap();
        let mut config = BTreeMap::new();
        config.insert(
            "local".into(),
            ServerConfig::Http {
                url: format!("http://{address}/mcp"),
            },
        );
        let clients = Clients::start(config).unwrap();
        let tool = clients
            .tools()
            .iter()
            .find(|t| t.remote_name == "meh_usage_summary")
            .unwrap();
        let result = clients.call(&tool.name, serde_json::json!({})).unwrap();
        assert!(result.contains("meh_usage_summary"));
        assert_eq!(backend.0.load(Ordering::SeqCst), 1);
        drop(clients);
        let _ = stop_tx.send(());
        server.join().unwrap();
    }
}
