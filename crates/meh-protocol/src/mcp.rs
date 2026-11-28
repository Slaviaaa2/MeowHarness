//! MCP configuration and server. Application capabilities are supplied by the host.
use anyhow::{Context, Result};
use rmcp::{
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    tool, tool_handler, tool_router, ServerHandler, ServiceExt,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, sync::Arc};

/// Common MCP configuration format used by other clients.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ServerConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
    },
    /// Session-only headers supplied by an ACP client; never serialize into config.
    #[serde(skip)]
    HttpWithHeaders {
        url: String,
        headers: BTreeMap<String, String>,
    },
}
impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio { command, args, .. } => f
                .debug_struct("Stdio")
                .field("command", command)
                .field("args", args)
                .field("env", &"[redacted]")
                .finish(),
            Self::Http { .. } => f.debug_struct("Http").field("url", &"[redacted]").finish(),
            Self::HttpWithHeaders { .. } => f
                .debug_struct("HttpWithHeaders")
                .field("url", &"[redacted]")
                .field("headers", &"[redacted]")
                .finish(),
        }
    }
}
impl ServerConfig {
    /// Construct an ephemeral HTTP server configuration without exposing header values in errors.
    pub fn http_with_headers(
        url: String,
        headers: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self> {
        let parsed =
            reqwest::Url::parse(&url).map_err(|_| anyhow::anyhow!("invalid MCP HTTP URL"))?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            anyhow::bail!("invalid MCP HTTP URL");
        }
        let mut normalized = BTreeMap::new();
        for (name, value) in headers {
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| anyhow::anyhow!("invalid MCP HTTP header name"))?;
            if matches!(
                name.as_str(),
                "host"
                    | "content-length"
                    | "connection"
                    | "transfer-encoding"
                    | "mcp-session-id"
                    | "mcp-protocol-version"
                    | "content-type"
                    | "accept"
            ) {
                anyhow::bail!("reserved MCP HTTP header");
            }
            reqwest::header::HeaderValue::from_str(&value)
                .map_err(|_| anyhow::anyhow!("invalid MCP HTTP header value"))?;
            if normalized.insert(name.as_str().to_owned(), value).is_some() {
                anyhow::bail!("duplicate MCP HTTP header");
            }
        }
        Ok(Self::HttpWithHeaders {
            url,
            headers: normalized,
        })
    }
}
#[derive(Deserialize, Default)]
struct ConfigFile {
    #[serde(rename = "mcpServers", default)]
    servers: BTreeMap<String, ServerConfig>,
}

/// Load existing files in increasing precedence order; later entries replace earlier ones.
pub fn load_servers(paths: &[impl AsRef<Path>]) -> Result<BTreeMap<String, ServerConfig>> {
    let mut servers = BTreeMap::new();
    for path in paths {
        let path = path.as_ref();
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let config: ConfigFile =
            serde_json::from_slice(&data).with_context(|| format!("parsing {}", path.display()))?;
        servers.extend(config.servers);
    }
    Ok(servers)
}

/// Host callbacks must perform authorization for operations that mutate state.
pub trait Backend: Send + Sync + 'static {
    fn invoke(&self, name: &str, arguments: Value) -> Result<Value>;
}

#[derive(Clone)]
pub struct Server {
    backend: Arc<dyn Backend>,
}
impl Server {
    pub fn new(backend: Arc<dyn Backend>) -> Self {
        Self { backend }
    }
    async fn invoke(&self, name: &'static str, args: Value) -> CallToolResult {
        let backend = self.backend.clone();
        match tokio::task::spawn_blocking(move || backend.invoke(name, args)).await {
            Ok(Ok(value)) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
            Ok(Err(error)) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
            Err(_) => CallToolResult::error(vec![ContentBlock::text("MCP backend failed")]),
        }
    }
}
#[derive(Deserialize, JsonSchema)]
pub struct SpawnArgs {
    pub task: String,
    pub provider: Option<String>,
    pub model: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
pub struct SendArgs {
    pub session_id: String,
    pub text: String,
}

#[tool_router]
impl Server {
    #[tool(description = "Get configured provider status")]
    async fn meh_providers_status(&self) -> CallToolResult {
        self.invoke("meh_providers_status", serde_json::json!({}))
            .await
    }
    #[tool(description = "Get provider usage summary")]
    async fn meh_usage_summary(&self) -> CallToolResult {
        self.invoke("meh_usage_summary", serde_json::json!({}))
            .await
    }
    #[tool(description = "Get current goal status")]
    async fn meh_goal_status(&self) -> CallToolResult {
        self.invoke("meh_goal_status", serde_json::json!({})).await
    }
    #[tool(description = "Spawn a subagent")]
    async fn meh_spawn_subagent(&self, Parameters(args): Parameters<SpawnArgs>) -> CallToolResult {
        self.invoke(
            "meh_spawn_subagent",
            serde_json::json!({"task":args.task,"provider":args.provider,"model":args.model}),
        )
        .await
    }
    #[tool(description = "Send a message to another session")]
    async fn meh_session_send(&self, Parameters(args): Parameters<SendArgs>) -> CallToolResult {
        self.invoke(
            "meh_session_send",
            serde_json::json!({"session_id":args.session_id,"text":args.text}),
        )
        .await
    }
}
#[tool_handler]
impl ServerHandler for Server {}

/// Serve MCP over standard input and output until the client disconnects.
pub async fn serve_stdio(backend: Arc<dyn Backend>) -> Result<()> {
    Server::new(backend)
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

/// Serve Streamable HTTP on an already-bound loopback listener. The same host
/// callbacks and authorization policy are used as with stdio.
pub async fn serve_http(
    listener: tokio::net::TcpListener,
    backend: Arc<dyn Backend>,
) -> Result<()> {
    use rmcp::transport::streamable_http_server::{
        session::local::LocalSessionManager,
        tower::{StreamableHttpServerConfig, StreamableHttpService},
    };
    if !listener.local_addr()?.ip().is_loopback() {
        anyhow::bail!("MCP HTTP listener must bind a loopback address");
    }
    let service: StreamableHttpService<Server, LocalSessionManager> = StreamableHttpService::new(
        move || Ok(Server::new(backend.clone())),
        Default::default(),
        StreamableHttpServerConfig::default().enforce_origin_validation(),
    );
    let router = axum::Router::new().nest_service("/mcp", service);
    axum::serve(listener, router).await?;
    Ok(())
}

/// Connect to a configured server. Dropping or cancelling the service shuts down a child transport.
pub async fn connect(
    config: &ServerConfig,
) -> Result<rmcp::service::RunningService<rmcp::RoleClient, ()>> {
    connect_in_directory(config, None).await
}

/// Connect to a server, starting stdio processes in the supplied session directory.
pub async fn connect_in_directory(
    config: &ServerConfig,
    cwd: Option<&Path>,
) -> Result<rmcp::service::RunningService<rmcp::RoleClient, ()>> {
    match config {
        ServerConfig::Stdio { command, args, env } => {
            let mut process = tokio::process::Command::new(command);
            process.args(args).envs(env);
            if let Some(cwd) = cwd {
                process.current_dir(cwd);
            }
            let transport = rmcp::transport::TokioChildProcess::new(process)?;
            Ok(().serve(transport).await?)
        }
        ServerConfig::Http { url } => {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let transport = rmcp::transport::StreamableHttpClientTransport::from_uri(url.clone());
            Ok(().serve(transport).await?)
        }
        ServerConfig::HttpWithHeaders { url, headers } => {
            // Public variants may be constructed directly; validate again before network I/O.
            ServerConfig::http_with_headers(url.clone(), headers.clone())?;
            use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
            use rmcp::transport::streamable_http_client::{
                StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
            };
            let mut values = HeaderMap::new();
            for (name, value) in headers {
                let name = HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| anyhow::anyhow!("invalid MCP HTTP header name"))?;
                if matches!(
                    name.as_str(),
                    "host"
                        | "content-length"
                        | "connection"
                        | "transfer-encoding"
                        | "mcp-session-id"
                        | "mcp-protocol-version"
                ) {
                    anyhow::bail!("reserved MCP HTTP header");
                }
                let mut value = HeaderValue::from_str(value)
                    .map_err(|_| anyhow::anyhow!("invalid MCP HTTP header value"))?;
                value.set_sensitive(true);
                if values.insert(name, value).is_some() {
                    anyhow::bail!("duplicate MCP HTTP header");
                }
            }
            let _ = rustls::crypto::ring::default_provider().install_default();
            let client = reqwest::Client::builder()
                .default_headers(values)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| anyhow::anyhow!("failed to configure MCP HTTP client"))?;
            let transport = StreamableHttpClientTransport::with_client(
                client,
                StreamableHttpClientTransportConfig::with_uri(url.clone()),
            );
            ().serve(transport)
                .await
                .map_err(|_| anyhow::anyhow!("MCP HTTP connection failed"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::CallToolRequestParams;
    struct Echo;
    impl Backend for Echo {
        fn invoke(&self, name: &str, _: Value) -> Result<Value> {
            if name == "meh_spawn_subagent" || name == "meh_session_send" {
                anyhow::bail!("not authorized");
            }
            Ok(serde_json::json!({"name":name}))
        }
    }
    #[test]
    fn config_files_merge_in_order_and_reject_invalid_json() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meh-mcp-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let global = dir.join("global.json");
        let project = dir.join("project.json");
        std::fs::write(
            &global,
            r#"{"mcpServers":{"alpha":{"command":"old"},"beta":{"url":"https://example.test/mcp"}}}"#,
        )?;
        std::fs::write(
            &project,
            r#"{"mcpServers":{"alpha":{"command":"new","args":["--stdio"]}}}"#,
        )?;
        let configs = load_servers(&[&global, &project])?;
        assert!(
            matches!(&configs["alpha"], ServerConfig::Stdio { command, args, .. } if command == "new" && args == &["--stdio"])
        );
        assert!(matches!(&configs["beta"], ServerConfig::Http { .. }));
        std::fs::write(&project, "{")?;
        assert!(load_servers(&[&project]).is_err());
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn http_roundtrip_rejects_browser_origin_and_non_loopback() -> Result<()> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(serve_http(listener, Arc::new(Echo)));
        let uri = format!("http://{address}/mcp");
        let transport = rmcp::transport::StreamableHttpClientTransport::from_uri(uri.clone());
        let client = ().serve(transport).await?;
        let tools = client.list_all_tools().await?;
        assert!(tools.iter().any(|tool| tool.name == "meh_usage_summary"));
        let result = client
            .call_tool(CallToolRequestParams::new("meh_usage_summary"))
            .await?;
        assert!(result.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("meh_usage_summary"));
        let denied = client
            .call_tool(
                CallToolRequestParams::new("meh_spawn_subagent").with_arguments(
                    serde_json::json!({"task":"test"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await?;
        assert_eq!(denied.is_error, Some(true));
        let response = reqwest::Client::new()
            .post(&uri)
            .header("origin", "https://evil.example")
            .body("{}")
            .send()
            .await?;
        assert_eq!(response.status().as_u16(), 403);
        let response = reqwest::Client::new()
            .post(&uri)
            .header("host", "attacker.example")
            .body("{}")
            .send()
            .await?;
        assert_eq!(response.status().as_u16(), 403);
        client.cancel().await?;
        server.abort();
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await?;
        assert!(serve_http(listener, Arc::new(Echo)).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn mcp_roundtrip_lists_and_calls_tool() -> Result<()> {
        let (server_io, client_io) = tokio::io::duplex(8192);
        let task = tokio::spawn(async move {
            Server::new(Arc::new(Echo))
                .serve(server_io)
                .await?
                .waiting()
                .await?;
            anyhow::Ok(())
        });
        let client = ().serve(client_io).await?;
        let tools = client.list_all_tools().await?;
        assert!(tools.iter().any(|tool| tool.name == "meh_usage_summary"));
        let result = client
            .call_tool(CallToolRequestParams::new("meh_usage_summary"))
            .await?;
        assert!(result.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("meh_usage_summary"));
        client.cancel().await?;
        task.await??;
        Ok(())
    }
}
