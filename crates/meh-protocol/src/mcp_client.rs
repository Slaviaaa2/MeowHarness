//! Long-lived synchronous bridge to configured MCP client connections.
use crate::mcp::{connect_in_directory, ServerConfig};
use anyhow::{anyhow, bail, Result};
use rmcp::{
    model::CallToolRequestParams,
    service::{RoleClient, RunningService},
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::mpsc, thread, time::Duration};

#[derive(Debug, Clone)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}
struct RemoteTool {
    server_index: usize,
    name: String,
}
enum Command {
    Call {
        name: String,
        args: Value,
        reply: mpsc::Sender<Result<String>>,
    },
}
pub struct Clients {
    tx: tokio::sync::mpsc::UnboundedSender<Command>,
    tools: Vec<Tool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Clients {
    pub fn start(config: BTreeMap<String, ServerConfig>) -> Result<Self> {
        Self::start_in_directory(config, None)
    }
    pub fn start_in_directory(
        config: BTreeMap<String, ServerConfig>,
        cwd: Option<std::path::PathBuf>,
    ) -> Result<Self> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
        let (init_tx, init_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().name("meh-mcp-clients".into()).spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(error) => { let _ = init_tx.send(Err(anyhow!(error))); return; }
            };
            runtime.block_on(async move {
                let mut services: Vec<RunningService<RoleClient, ()>> = Vec::new();
                let mut tools = Vec::new();
                let mut routes = BTreeMap::new();
                let initialized: Result<()> = async {
                    for (server_name, config) in config {
                        let service = tokio::time::timeout(Duration::from_secs(30), connect_in_directory(&config, cwd.as_deref())).await.map_err(|_| anyhow!("MCP connection timed out: {server_name}"))??;
                        let mut discovered = tokio::time::timeout(Duration::from_secs(30), service.list_all_tools()).await.map_err(|_| anyhow!("MCP discovery timed out: {server_name}"))??;
                        discovered.sort_by(|a, b| a.name.cmp(&b.name));
                        let server_index = services.len();
                        for (tool_index, remote) in discovered.into_iter().enumerate() {
                            let alias = format!("mcp_{server_index}_{tool_index}");
                            routes.insert(alias.clone(), RemoteTool { server_index, name: remote.name.to_string() });
                            tools.push(Tool { name: alias, description: format!("MCP {server_name} / {}: {}", remote.name, remote.description.as_deref().unwrap_or("")), input_schema: Value::Object((*remote.input_schema).clone()) });
                        }
                        services.push(service);
                    }
                    Ok(())
                }.await;
                match initialized { Ok(()) => { if init_tx.send(Ok(tools)).is_err() { return; } }, Err(e) => { let _ = init_tx.send(Err(e)); return; } }
                while let Some(Command::Call { name, args, reply }) = rx.recv().await {
                    let result = async {
                        let route = routes.get(&name).ok_or_else(|| anyhow!("unknown MCP tool"))?;
                        let object = args.as_object().cloned().ok_or_else(|| anyhow!("MCP arguments must be an object"))?;
                        let params = CallToolRequestParams::new(route.name.clone()).with_arguments(object);
                        let result = tokio::time::timeout(Duration::from_secs(120), services[route.server_index].call_tool(params)).await.map_err(|_| anyhow!("MCP tool call timed out; the remote operation may still complete"))??;
                        if result.is_error == Some(true) { bail!("MCP tool returned an error: {}", serde_json::to_string(&result.content)?); }
                        Ok(serde_json::to_string(&result)?)
                    }.await;
                    let _ = reply.send(result);
                }
                for service in services { let _ = service.cancel().await; }
            });
        })?;
        let tools = match init_rx.recv() {
            Ok(result) => result?,
            Err(_) => bail!("MCP client worker terminated during setup"),
        };
        Ok(Self {
            tx,
            tools,
            worker: Some(worker),
        })
    }
    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }
    pub fn call(&self, name: &str, args: Value) -> Result<String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Command::Call {
                name: name.into(),
                args,
                reply,
            })
            .map_err(|_| anyhow!("MCP client closed"))?;
        rx.recv().map_err(|_| anyhow!("MCP client closed"))?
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
            .find(|t| t.description.contains("meh_usage_summary"))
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
        let error = match Clients::start(servers) {
            Ok(_) => panic!("redirect must not succeed"),
            Err(error) => error,
        };
        assert!(!error.to_string().contains("no-leak-test"));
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
            .find(|t| t.description.contains("meh_usage_summary"))
            .unwrap();
        let result = clients.call(&tool.name, serde_json::json!({})).unwrap();
        assert!(result.contains("meh_usage_summary"));
        assert_eq!(backend.0.load(Ordering::SeqCst), 1);
        drop(clients);
        let _ = stop_tx.send(());
        server.join().unwrap();
    }
}
