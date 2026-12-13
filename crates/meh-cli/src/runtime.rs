#[path = "acp_approval.rs"]
mod acp_approval;
#[path = "acp_host.rs"]
mod acp_host;
#[path = "cli_commands.rs"]
mod cli_commands;
#[path = "mcp_actions.rs"]
mod mcp_actions;
pub use cli_commands::{
    print_completion, show_history, show_mcp_list, show_providers, show_usage, use_reset_ticket,
};
use meh_config::{
    credentials::{CredentialStore, InMemoryCredentialStore, KeyringCredentialStore},
    startup::LastSessionSnapshot,
    AppConfig,
};
#[cfg(test)]
use meh_core::ResetEventKind;
use meh_core::{MehError, ProviderConfig, ProviderKind, ProviderStatus, ResetEvent};
use meh_providers::{
    usage_service::{Provider, ResetEventSink, UsageService},
    AcpAgentAdapter, AnthropicCompatAdapter, ClaudeCliAdapter, CodexCliAdapter, GeminiAdapter,
    GenericCliAdapter, GrokAdapter, OpenAiCompatAdapter, ProviderAdapter, UsageTracker,
};
use meh_storage::{HistoryStore, SqliteHistoryStore};
use meh_tui::{
    dashboard::{DashboardAction, DashboardData},
    TimelineEntry, TuiEvent,
};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[path = "dashboard_actions.rs"]
mod dashboard_actions;

fn skill_prompt(
    registry: &meh_config::skills::SkillRegistry,
    roots: &[std::path::PathBuf],
) -> Option<String> {
    let mut context = registry.system_context();
    if !roots.is_empty() {
        context.push_str("\n\n# Additional workspace directories\n");
        for root in roots {
            context.push_str(&format!("- {}\n", root.display()));
        }
    }
    (!context.is_empty()).then_some(context)
}

enum Adapter {
    OpenAi(OpenAiCompatAdapter),
    Anthropic(AnthropicCompatAdapter),
    Grok(GrokAdapter),
    Gemini(GeminiAdapter),
    ChatGpt(meh_providers::chatgpt_oauth::ChatGptOAuthAdapter),
    Claude(ClaudeCliAdapter),
    Codex(CodexCliAdapter),
    OpenCode(meh_providers::OpenCodeCliAdapter),
    Generic(GenericCliAdapter),
    Acp(AcpAgentAdapter),
}
impl Adapter {
    fn new(config: ProviderConfig) -> meh_core::Result<Self> {
        Self::new_with_permissions(config, Arc::new(meh_providers::acp::DenyPermissions))
    }
    fn new_with_permissions(
        config: ProviderConfig,
        permissions: Arc<dyn meh_providers::acp::PermissionHandler>,
    ) -> meh_core::Result<Self> {
        let store: Arc<dyn CredentialStore> = if config.auth_method == meh_core::AuthMethod::None {
            Arc::new(InMemoryCredentialStore::default())
        } else {
            Arc::new(KeyringCredentialStore::new())
        };
        Self::with_store_and_permissions_at(config, store, permissions, None, None, &[])
    }
    fn new_with_permissions_at(
        config: ProviderConfig,
        permissions: Arc<dyn meh_providers::acp::PermissionHandler>,
        cwd: &Path,
        acp_servers: Option<Vec<agent_client_protocol::v1::schema::McpServer>>,
        additional_roots: &[std::path::PathBuf],
    ) -> meh_core::Result<Self> {
        let store: Arc<dyn CredentialStore> = if config.auth_method == meh_core::AuthMethod::None {
            Arc::new(InMemoryCredentialStore::default())
        } else {
            Arc::new(KeyringCredentialStore::new())
        };
        Self::with_store_and_permissions_at(
            config,
            store,
            permissions,
            Some(cwd),
            acp_servers,
            additional_roots,
        )
    }
    fn with_store(
        config: ProviderConfig,
        store: Arc<dyn CredentialStore>,
    ) -> meh_core::Result<Self> {
        Self::with_store_and_permissions_at(
            config,
            store,
            Arc::new(meh_providers::acp::DenyPermissions),
            None,
            None,
            &[],
        )
    }
    fn with_store_and_permissions_at(
        config: ProviderConfig,
        store: Arc<dyn CredentialStore>,
        permissions: Arc<dyn meh_providers::acp::PermissionHandler>,
        cwd: Option<&Path>,
        acp_servers: Option<Vec<agent_client_protocol::v1::schema::McpServer>>,
        additional_roots: &[std::path::PathBuf],
    ) -> meh_core::Result<Self> {
        Ok(match config.kind {
            ProviderKind::OpenAiCompat => Self::OpenAi(OpenAiCompatAdapter::new(config, store)?),
            ProviderKind::AnthropicCompat => {
                Self::Anthropic(AnthropicCompatAdapter::new(config, store)?)
            }
            ProviderKind::Grok => Self::Grok(GrokAdapter::new(config, store)?),
            ProviderKind::Gemini => Self::Gemini(GeminiAdapter::new(config, store)?),
            ProviderKind::ChatGptOAuth => {
                Self::ChatGpt(meh_providers::chatgpt_oauth::ChatGptOAuthAdapter::new(
                    config,
                    store,
                    meh_config::global_meh_dir(),
                )?)
            }
            ProviderKind::ClaudeCli => Self::Claude(ClaudeCliAdapter::new(config)),
            ProviderKind::CodexCli => Self::Codex(CodexCliAdapter::new(config)),
            ProviderKind::OpenCodeCli => {
                Self::OpenCode(meh_providers::OpenCodeCliAdapter::new(config))
            }
            ProviderKind::CustomCli => Self::Generic(GenericCliAdapter::new(config)),
            ProviderKind::AcpAgent => {
                let cwd = match cwd {
                    Some(cwd) => cwd.to_path_buf(),
                    None => std::env::current_dir()?,
                };
                let servers = match acp_servers {
                    Some(servers) => servers,
                    None => acp_mcp_servers(&cwd).map_err(|e| MehError::Config(e.to_string()))?,
                };
                Self::Acp(AcpAgentAdapter::new_with_additional_roots(
                    config,
                    cwd,
                    additional_roots.to_vec(),
                    servers,
                    permissions,
                )?)
            }
        })
    }
    fn adapter(&self) -> &dyn ProviderAdapter {
        match self {
            Self::OpenAi(x) => x,
            Self::Anthropic(x) => x,
            Self::Grok(x) => x,
            Self::Gemini(x) => x,
            Self::ChatGpt(x) => x,
            Self::Claude(x) => x,
            Self::Codex(x) => x,
            Self::OpenCode(x) => x,
            Self::Generic(x) => x,
            Self::Acp(x) => x,
        }
    }
    fn tracker(&self) -> Option<&dyn UsageTracker> {
        match self {
            Self::OpenAi(x) => Some(x),
            Self::Anthropic(x) => Some(x),
            Self::Grok(x) => Some(x),
            Self::Gemini(x) => Some(x),
            Self::ChatGpt(x) => Some(x),
            Self::Claude(x) => Some(x),
            Self::Codex(x) => Some(x),
            Self::OpenCode(x) => Some(x),
            _ => None,
        }
    }
}
impl Adapter {
    fn into_provider(self) -> Arc<dyn ProviderAdapter> {
        match self {
            Self::OpenAi(x) => Arc::new(x),
            Self::Anthropic(x) => Arc::new(x),
            Self::Grok(x) => Arc::new(x),
            Self::Gemini(x) => Arc::new(x),
            Self::ChatGpt(x) => Arc::new(x),
            Self::Claude(x) => Arc::new(x),
            Self::Codex(x) => Arc::new(x),
            Self::OpenCode(x) => Arc::new(x),
            Self::Generic(x) => Arc::new(x),
            Self::Acp(x) => Arc::new(x),
        }
    }
}

struct RuntimeSubagentSpawner {
    registry: Arc<meh_orchestrator::subagents::SubagentRegistry>,
    config: AppConfig,
    cwd: std::path::PathBuf,
    db: std::path::PathBuf,
    session: uuid::Uuid,
    tx: Sender<TuiEvent>,
}
impl meh_orchestrator::subagents::SubagentSpawner for RuntimeSubagentSpawner {
    fn spawn(
        &self,
        mut request: meh_orchestrator::SubagentRequest,
    ) -> Result<meh_core::SubagentRunInfo, String> {
        if request.provider_id.is_empty() {
            request.provider_id = self
                .config
                .general
                .default_provider
                .clone()
                .or_else(|| {
                    self.config
                        .providers
                        .iter()
                        .find(|p| p.enabled)
                        .map(|p| p.id.clone())
                })
                .unwrap_or_default();
        }
        let cfg = self
            .config
            .providers
            .iter()
            .find(|p| p.enabled && p.id == request.provider_id)
            .ok_or("unknown or disabled provider")?
            .clone();
        let model = request
            .model_id
            .clone()
            .or(cfg.default_model.clone())
            .filter(|m| !m.is_empty())
            .ok_or("model is required")?;
        request.model_id = Some(model.clone());
        let adapter = Adapter::new(cfg)
            .map_err(|e| e.to_string())?
            .into_provider();
        let mut supervisor =
            meh_orchestrator::supervisor::SubagentSupervisor::with_workspace(&self.cwd)
                .map_err(|e| e.to_string())?;
        supervisor.register(adapter);
        let run_request = request.clone();
        let db = self.db.clone();
        let session = self.session;
        let provider = request.provider_id.clone();
        let run_model = model.clone();
        let registry = self.registry.clone();
        let tx = self.tx.clone();
        let result = meh_orchestrator::subagents::spawn_background(
            self.registry.clone(),
            request,
            model,
            move |cancel| {
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return Err("cancelled".into());
                }
                let response = supervisor.run(&run_request).map_err(|e| e.to_string())?;
                if let Err(e) =
                    record_subagent_usage(&db, session, &provider, &run_model, response.usage)
                {
                    report(&tx, format!("Could not record subagent usage: {e}"));
                }
                Ok(meh_orchestrator::subagents::SubagentOutcome {
                    output: response.text,
                    usage: response.usage,
                    worktree_path: supervisor
                        .created_worktrees()
                        .ok()
                        .and_then(|v| v.into_iter().next()),
                })
            },
            {
                let tx = self.tx.clone();
                move |_| {
                    let _ = tx.send(TuiEvent::SubagentsUpdated(registry.list()));
                }
            },
        )?;
        let _ = self
            .tx
            .send(TuiEvent::SubagentsUpdated(self.registry.list()));
        Ok(result)
    }
    fn list(&self) -> Vec<meh_core::SubagentRunInfo> {
        self.registry.list()
    }
    fn get(&self, id: &str) -> Option<meh_core::SubagentRunInfo> {
        self.registry.get(id)
    }
    fn cancel(&self, id: &str) -> Result<meh_core::SubagentRunInfo, String> {
        let result = self.registry.cancel(id);
        let _ = self
            .tx
            .send(TuiEvent::SubagentsUpdated(self.registry.list()));
        result
    }
}
struct TaskPump {
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    shells: Arc<meh_orchestrator::shell_manager::ShellManager>,
}
impl Drop for TaskPump {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.shells.kill_all();
    }
}

fn acp_mcp_servers(
    cwd: &Path,
) -> anyhow::Result<Vec<agent_client_protocol::v1::schema::McpServer>> {
    Ok(to_acp_mcp_servers(merged_mcp_servers(
        cwd,
        Default::default(),
    )?))
}
fn merged_mcp_servers(
    cwd: &Path,
    client_servers: std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
) -> anyhow::Result<std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>> {
    let mut servers = meh_protocol::mcp::load_servers(&[
        meh_config::global_meh_dir().join("mcp.json"),
        cwd.join(".mcp.json"),
        cwd.join(".meh/mcp.json"),
    ])?;
    for (name, server) in client_servers {
        if servers.insert(name, server).is_some() {
            anyhow::bail!("client MCP server name conflicts with configured server");
        }
    }
    Ok(servers)
}
fn to_acp_mcp_servers(
    servers: std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
) -> Vec<agent_client_protocol::v1::schema::McpServer> {
    use agent_client_protocol::v1::schema::{
        EnvVariable, McpServer, McpServerHttp, McpServerStdio,
    };
    use meh_protocol::mcp::ServerConfig;
    servers
        .into_iter()
        .map(|(name, server)| match server {
            ServerConfig::Stdio { command, args, env } => McpServer::Stdio(
                McpServerStdio::new(name, command).args(args).env(
                    env.into_iter()
                        .map(|(name, value)| EnvVariable::new(name, value))
                        .collect(),
                ),
            ),
            ServerConfig::Http { url } => McpServer::Http(McpServerHttp::new(name, url)),
            ServerConfig::HttpWithHeaders { url, headers } => McpServer::Http(
                McpServerHttp::new(name, url).headers(
                    headers
                        .into_iter()
                        .map(|(name, value)| {
                            agent_client_protocol::v1::schema::HttpHeader::new(name, value)
                        })
                        .collect(),
                ),
            ),
        })
        .collect()
}

struct McpTools(meh_protocol::mcp_client::Clients);
impl meh_orchestrator::tool_loop::ExternalTools for McpTools {
    fn definitions(&self) -> Vec<meh_providers::ToolDefinition> {
        self.0
            .tools()
            .iter()
            .map(|t| meh_providers::ToolDefinition {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
            })
            .collect()
    }
    fn call(&self, name: &str, args: serde_json::Value) -> std::result::Result<String, String> {
        self.0.call(name, args).map_err(|e| e.to_string())
    }
}

fn build_cli_mcp_config_json(
    servers: &std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
) -> Option<String> {
    if servers.is_empty() {
        return None;
    }
    let mut map = serde_json::Map::new();
    for (name, server) in servers {
        let entry = match server {
            meh_protocol::mcp::ServerConfig::Stdio { command, args, env } => {
                let mut obj = serde_json::Map::new();
                obj.insert("command".into(), serde_json::json!(command));
                if !args.is_empty() {
                    obj.insert("args".into(), serde_json::json!(args));
                }
                if !env.is_empty() {
                    obj.insert("env".into(), serde_json::json!(env));
                }
                serde_json::Value::Object(obj)
            }
            meh_protocol::mcp::ServerConfig::Http { url } => serde_json::json!({
                "type": "http",
                "url": url,
            }),
            meh_protocol::mcp::ServerConfig::HttpWithHeaders { url, headers } => {
                let mut obj = serde_json::Map::new();
                obj.insert("type".into(), serde_json::json!("http"));
                obj.insert("url".into(), serde_json::json!(url));
                if !headers.is_empty() {
                    obj.insert("headers".into(), serde_json::json!(headers));
                }
                serde_json::Value::Object(obj)
            }
        };
        map.insert(name.clone(), entry);
    }
    serde_json::to_string(&serde_json::json!({ "mcpServers": map })).ok()
}

/// Structured progress of one turn for front-ends that render more than plain text (ACP).
enum TurnEvent<'a> {
    Text(&'a str),
    Reasoning(&'a str),
    ToolStarted {
        id: &'a str,
        name: &'a str,
        arguments: &'a str,
    },
    ToolFinished {
        id: &'a str,
        output: &'a str,
        is_error: bool,
    },
}

/// Conversation history and tool permissions for a single client session.
struct ConversationRunner {
    cwd: std::path::PathBuf,
    effort: meh_core::ReasoningEffort,
    cli_tool_mode: meh_core::CliToolMode,
    cli_mcp_json: Option<String>,
    /// One thread for the whole session: switching provider or model keeps the context.
    history: Vec<meh_providers::ConversationMessage>,
    engine: meh_orchestrator::tools::ToolEngine,
    /// Project instructions and skills; sent to every provider.
    system_prompt: Option<String>,
    /// Harness identity, environment and tool guidance; only for meh's own tool loop.
    base_prompt: String,
    mcp: Option<McpTools>,
}
impl ConversationRunner {
    fn new(config: &AppConfig, cwd: &Path) -> anyhow::Result<Self> {
        Self::new_with_mcp(config, cwd, std::collections::BTreeMap::new())
    }
    fn new_with_mcp(
        config: &AppConfig,
        cwd: &Path,
        client_servers: std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    ) -> anyhow::Result<Self> {
        let servers = merged_mcp_servers(cwd, client_servers)?;
        Self::new_with_resolved_mcp(config, cwd, &[], Some(servers))
    }
    fn new_with_resolved_mcp(
        config: &AppConfig,
        cwd: &Path,
        additional_roots: &[std::path::PathBuf],
        servers: Option<std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>>,
    ) -> anyhow::Result<Self> {
        let raw_mode = config.general.default_permission_mode.trim();
        if !raw_mode.eq_ignore_ascii_case("plan")
            && meh_core::PermissionMode::parse(raw_mode).is_none()
        {
            anyhow::bail!("Unknown permission mode: {raw_mode}");
        }
        let policy = config.effective_permissions();
        let cli_mcp_json = servers.as_ref().and_then(build_cli_mcp_config_json);
        let mcp = match servers {
            Some(servers) if !servers.is_empty() => Some(McpTools(
                meh_protocol::mcp_client::Clients::start_in_directory(
                    servers,
                    Some(cwd.to_path_buf()),
                )?,
            )),
            _ => None,
        };
        let registry = meh_config::skills::SkillRegistry::discover(Some(cwd), &config.skills);
        let mut engine =
            meh_orchestrator::tools::ToolEngine::with_policy(cwd, additional_roots, policy)?;
        engine.set_web_search_config(config.web_search.clone());
        engine.set_remotes(config.remotes.clone());
        engine.set_web_search_credentials(Arc::new(KeyringCredentialStore::new()));
        engine
            .secrets_mut()
            .set_persistent_store(Arc::new(KeyringCredentialStore::new()));
        Ok(Self {
            cwd: cwd.to_path_buf(),
            effort: config.general.reasoning_effort,
            cli_tool_mode: config.general.cli_tool_mode,
            cli_mcp_json,
            history: Vec::new(),
            engine,
            system_prompt: skill_prompt(&registry, additional_roots),
            base_prompt: meh_orchestrator::prompt::base_system_prompt(
                &meh_orchestrator::prompt::PromptEnv::detect(cwd),
            ),
            mcp,
        })
    }
    fn complete(
        &mut self,
        adapter: &dyn ProviderAdapter,
        model: &str,
        prompt: &str,
        approval_tx: Option<&Sender<TuiEvent>>,
    ) -> meh_core::Result<meh_providers::CompletionResponse> {
        self.complete_controlled(adapter, model, prompt, approval_tx, None)
    }
    fn complete_controlled(
        &mut self,
        adapter: &dyn ProviderAdapter,
        model: &str,
        prompt: &str,
        approval_tx: Option<&Sender<TuiEvent>>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> meh_core::Result<meh_providers::CompletionResponse> {
        self.complete_observed(adapter, model, prompt, approval_tx, cancel, &mut |_| {})
    }
    /// Run one turn. TUI events (activity, streamed text, approvals, secrets) go to
    /// `approval_tx`; `observer` additionally receives structured progress.
    fn complete_observed(
        &mut self,
        adapter: &dyn ProviderAdapter,
        model: &str,
        prompt: &str,
        approval_tx: Option<&Sender<TuiEvent>>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        observer: &mut dyn FnMut(TurnEvent<'_>),
    ) -> meh_core::Result<meh_providers::CompletionResponse> {
        use meh_providers::{ConversationMessage, ConversationRequest};
        let is_cancelled =
            || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
        if is_cancelled() {
            return Err(MehError::Interrupted);
        }
        let observer = std::cell::RefCell::new(observer);
        let emit = |event: TurnEvent<'_>| {
            if !is_cancelled() {
                (observer.borrow_mut())(event);
            }
        };
        let tui = |event: TuiEvent| {
            if !is_cancelled() {
                if let Some(tx) = approval_tx {
                    let _ = tx.send(event);
                }
            }
        };
        let ask = |name: &str, arguments: String| -> bool {
            if is_cancelled() {
                return false;
            }
            let Some(tx) = approval_tx else {
                return false;
            };
            let (reply, rx) = mpsc::channel();
            tx.send(TuiEvent::ToolApproval {
                name: name.to_string(),
                arguments,
                reply,
            })
            .is_ok()
                && rx.recv().unwrap_or(false)
        };
        if !matches!(
            adapter.kind(),
            ProviderKind::OpenAiCompat
                | ProviderKind::AnthropicCompat
                | ProviderKind::Grok
                | ProviderKind::Gemini
                | ProviderKind::ChatGptOAuth
        ) {
            tui(TuiEvent::Activity(format!(
                "Working ({}:{model})…",
                adapter.id()
            )));
            // Native agents report tool use but not completion.
            let mut on_text = |delta: &str| {
                tui(TuiEvent::AssistantDelta(delta.to_owned()));
                emit(TurnEvent::Text(delta));
            };
            let mut on_status = |status: &str| tui(TuiEvent::Activity(status.to_string()));
            let mut on_tool = |tool_name: &str, raw_args: &str| {
                tui(TuiEvent::Entry(TimelineEntry::ToolCall {
                    name: tool_name.to_string(),
                    detail: compact_tool_detail(tool_name, raw_args),
                }));
                emit(TurnEvent::ToolStarted {
                    id: &format!("native-{}", uuid::Uuid::new_v4()),
                    name: tool_name,
                    arguments: raw_args,
                });
            };
            let mut approve = |tool_name: &str, arguments: &str| -> bool {
                ask(tool_name, arguments.to_string())
            };
            let mut ctx = meh_providers::NativeTurnContext {
                cwd: Some(&self.cwd),
                policy: self.engine.policy(),
                effort: self.effort,
                cli_tool_mode: self.cli_tool_mode,
                mcp_config_json: self.cli_mcp_json.as_deref(),
                cancel,
                on_text: &mut on_text,
                on_status: &mut on_status,
                on_tool: &mut on_tool,
                approve: &mut approve,
            };
            let response = adapter.complete_native_turn(
                meh_providers::CompletionRequest {
                    model: model.into(),
                    system_prompt: self.system_prompt.clone(),
                    prompt: prompt.into(),
                },
                &mut ctx,
            )?;
            if is_cancelled() {
                return Err(MehError::Interrupted);
            }
            return Ok(response);
        }
        let mut messages = self.history.clone();
        messages.push(ConversationMessage::User {
            text: prompt.into(),
        });
        let mut request = ConversationRequest {
            model: model.into(),
            system_prompt: Some(meh_orchestrator::prompt::compose_system_prompt(
                &self.base_prompt,
                self.system_prompt.as_deref(),
            )),
            messages,
        };
        let hooks = meh_orchestrator::tool_loop::LoopHooks {
            approve: Box::new(|call, args| {
                let arguments = serde_json::to_string_pretty(args)
                    .unwrap_or_else(|_| "<invalid arguments>".into());
                ask(&call.name, arguments)
            }),
            on_secret: Box::new(|req| {
                use meh_orchestrator::secrets::SecretGrant;
                use meh_tui::SecretPromptResponse;
                if is_cancelled() {
                    return SecretGrant::Declined;
                }
                let Some(tx) = approval_tx else {
                    return SecretGrant::Declined;
                };
                let (reply, rx) = mpsc::channel();
                if tx
                    .send(TuiEvent::SecretRequest {
                        name: req.name.clone(),
                        prompt: req.prompt.clone(),
                        suggested_scope: req.suggested_scope,
                        delivery: req.delivery,
                        has_stored_persistent: req.has_stored_persistent,
                        reply,
                    })
                    .is_err()
                {
                    return SecretGrant::Declined;
                }
                match rx.recv().unwrap_or(SecretPromptResponse::Declined) {
                    SecretPromptResponse::Provided {
                        ref value,
                        scope,
                        delivery,
                    } => SecretGrant::Provided {
                        value: zeroize::Zeroizing::new(value.clone()),
                        scope,
                        delivery,
                    },
                    SecretPromptResponse::UseStored { delivery } => {
                        SecretGrant::UseStored { delivery }
                    }
                    SecretPromptResponse::Declined => SecretGrant::Declined,
                }
            }),
            on_text: Box::new(|delta| {
                tui(TuiEvent::AssistantDelta(delta.to_owned()));
                emit(TurnEvent::Text(delta));
            }),
            on_reasoning: Box::new(|delta| emit(TurnEvent::Reasoning(delta))),
            on_status: Box::new(|status| tui(TuiEvent::Activity(status.to_string()))),
            on_tool_start: Box::new(|call| {
                tui(TuiEvent::Entry(TimelineEntry::ToolCall {
                    name: call.name.clone(),
                    detail: compact_tool_detail(&call.name, &call.arguments),
                }));
                emit(TurnEvent::ToolStarted {
                    id: &call.id,
                    name: &call.name,
                    arguments: &call.arguments,
                });
            }),
            on_tool_end: Box::new(|call, output, is_error| {
                emit(TurnEvent::ToolFinished {
                    id: &call.id,
                    output,
                    is_error,
                })
            }),
            cancel,
        };
        let result = meh_orchestrator::tool_loop::run_hooked(
            adapter,
            &mut request,
            &mut self.engine,
            meh_orchestrator::tool_loop::DEFAULT_MAX_ROUNDS,
            self.mcp
                .as_ref()
                .map(|m| m as &dyn meh_orchestrator::tool_loop::ExternalTools),
            hooks,
        );
        // Tool effects may have happened before a later provider error. Keep their results.
        self.history = request.messages;
        let result = result?;
        Ok(meh_providers::CompletionResponse {
            text: result.text,
            usage: result.usage,
            provider_items: vec![],
            tool_calls: Vec::new(),
        })
    }
}

fn compact_tool_detail(tool_name: &str, raw_args: &str) -> String {
    if tool_name == "request_secret" {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw_args) {
            if let Some(name) = v["name"].as_str() {
                return format!("secret '{name}' (masked)");
            }
        }
        return "secret request (masked)".into();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw_args) {
        let summary = ["path", "command", "pattern", "directory"]
            .iter()
            .find_map(|key| v[*key].as_str())
            .unwrap_or(raw_args);
        let summary: String = summary.chars().take(120).collect();
        let pretty = serde_json::to_string_pretty(&v).unwrap_or_default();
        let detail: String = pretty
            .lines()
            .take(60)
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(4000)
            .collect();
        return format!("{summary}\n{detail}");
    }
    raw_args.chars().take(120).collect()
}

fn register_provider(
    form: &meh_tui::dashboard::LoginSubmission,
) -> anyhow::Result<(AppConfig, ProviderConfig)> {
    register_provider_at(
        form,
        &meh_config::global_meh_dir().join("config.toml"),
        Arc::new(KeyringCredentialStore::new()),
    )
}
fn register_provider_at(
    form: &meh_tui::dashboard::LoginSubmission,
    path: &Path,
    credentials: Arc<dyn CredentialStore>,
) -> anyhow::Result<(AppConfig, ProviderConfig)> {
    use meh_core::AuthMethod;
    if form.id.is_empty()
        || !form
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        anyhow::bail!("Invalid provider ID");
    }
    let kind = match form.template {
        0 => ProviderKind::OpenAiCompat,
        1 => ProviderKind::AnthropicCompat,
        2 => ProviderKind::ClaudeCli,
        4 => ProviderKind::CodexCli,
        9 => ProviderKind::OpenCodeCli,
        5 => ProviderKind::Grok,
        6 => ProviderKind::Gemini,
        7 => ProviderKind::AcpAgent,
        8 => ProviderKind::CustomCli,
        3 => anyhow::bail!("ChatGPT uses the browser sign-in flow"),
        _ => anyhow::bail!("Unknown login template"),
    };
    let is_cli = matches!(
        kind,
        ProviderKind::ClaudeCli
            | ProviderKind::CodexCli
            | ProviderKind::OpenCodeCli
            | ProviderKind::CustomCli
            | ProviderKind::AcpAgent
    );
    if !is_cli && form.endpoint.contains(['@', '?', '#']) {
        anyhow::bail!("Base URL cannot contain user information, query, or fragment");
    }
    if kind == ProviderKind::CustomCli && form.endpoint.trim().is_empty() {
        anyhow::bail!("CLI command is required");
    }
    if kind == ProviderKind::AcpAgent && form.endpoint.trim().is_empty() {
        anyhow::bail!("Agent command is required");
    }
    let mut config = AppConfig::load_from_path(path)?;
    if config.providers.iter().any(|p| p.id == form.id) {
        anyhow::bail!("Provider ID already exists");
    }
    let has_secret = kind != ProviderKind::AcpAgent && !form.secret.is_empty();
    let auth_method = if kind == ProviderKind::AcpAgent {
        AuthMethod::None
    } else if is_cli {
        AuthMethod::CliSession
    } else if has_secret {
        AuthMethod::ApiKey
    } else {
        AuthMethod::None
    };
    let optional_endpoint =
        (!form.endpoint.trim().is_empty()).then(|| form.endpoint.trim().to_string());
    let provider = ProviderConfig {
        id: form.id.clone(),
        display_name: form.id.clone(),
        kind,
        enabled: true,
        base_url: if is_cli {
            None
        } else {
            optional_endpoint.clone()
        },
        default_model: (!form.model.trim().is_empty()).then(|| form.model.trim().to_string()),
        command: if kind == ProviderKind::AcpAgent {
            // `npx some-agent --acp` → program `npx`, args `["some-agent", "--acp"]`.
            form.endpoint.split_whitespace().next().map(str::to_string)
        } else if is_cli {
            optional_endpoint
        } else {
            None
        },
        args: match kind {
            ProviderKind::CustomCli => vec!["{{prompt}}".into()],
            ProviderKind::AcpAgent => form
                .endpoint
                .split_whitespace()
                .skip(1)
                .map(str::to_string)
                .collect(),
            _ => vec![],
        },
        auth_method,
        reset_ticket_supported: false,
    };
    if has_secret {
        if credentials.get_secret(&provider.id)?.is_some() {
            anyhow::bail!("A credential for this provider ID already exists");
        }
        credentials.set_secret(&provider.id, &form.secret)?;
    }
    let probe_store: Arc<dyn CredentialStore> = if has_secret {
        credentials.clone()
    } else {
        Arc::new(InMemoryCredentialStore::default())
    };
    let result = (|| -> anyhow::Result<()> {
        let adapter = Adapter::with_store(provider.clone(), probe_store)?;
        let mut status = adapter.adapter().health_check()?;
        if kind == ProviderKind::AcpAgent {
            for _ in 0..100 {
                if matches!(status, ProviderStatus::Ready) {
                    break;
                }
                if matches!(&adapter, Adapter::Acp(acp) if acp.is_closed()) {
                    anyhow::bail!("Provider probe returned Offline: ACP session closed");
                }
                std::thread::sleep(Duration::from_millis(50));
                status = adapter.adapter().health_check()?;
            }
        }
        match status {
            ProviderStatus::Ready => {}
            status => anyhow::bail!("Provider probe returned {status:?}"),
        }
        config.providers.push(provider.clone());
        if config.general.default_provider.is_none() {
            config.general.default_provider = Some(provider.id.clone());
        }
        config.save_to_path(path)?;
        Ok(())
    })();
    if let Err(error) = result {
        if has_secret {
            credentials.delete_secret(&provider.id).map_err(|_| anyhow::anyhow!("Setup failed and credential cleanup failed; remove the credential for {} manually", provider.id))?;
        }
        return Err(error);
    }
    Ok((config, provider))
}
struct Sink<'a>(&'a SqliteHistoryStore);
impl ResetEventSink for Sink<'_> {
    fn record(&self, event: &ResetEvent) -> meh_core::Result<()> {
        self.0.record_reset_event(event.clone())
    }
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn store(path: &Path) -> meh_core::Result<SqliteHistoryStore> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    SqliteHistoryStore::open(path)
}
fn report(tx: &Sender<TuiEvent>, message: impl Into<String>) {
    let _ = tx.send(TuiEvent::Entry(TimelineEntry::System(message.into())));
}

/// Maximum time an inline `!command` may run before it is left running in `/shells`.
const INLINE_SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Maximum bytes of inline `!command` output echoed into the timeline (tail kept).
const INLINE_SHELL_OUTPUT_CAP: usize = 16 * 1024;

/// A user-typed `!command` (inline) or `!&command` (background) awaiting execution.
struct ShellEscape {
    command: String,
    inline: bool,
    decision: meh_core::PermissionDecision,
}

/// Permission decision for user shell escapes: the same `shell` tool rule the agent obeys.
/// Unknown/unmapped decisions fail closed.
fn shell_escape_decision(policy: &meh_core::PermissionPolicy) -> meh_core::PermissionDecision {
    policy
        .decision_for_tool("shell")
        .unwrap_or(meh_core::PermissionDecision::Deny)
}

/// Keep the last `cap` bytes of shell output on a char boundary, marking the cut.
fn tail_output(output: &str, cap: usize) -> (String, bool) {
    if output.len() <= cap {
        return (output.to_string(), false);
    }
    let mut start = output.len() - cap;
    while !output.is_char_boundary(start) {
        start += 1;
    }
    (output[start..].to_string(), true)
}

/// Gate a shell escape through the permission policy (Allow / Ask → approval card /
/// Deny), then run it with the conversation's secret vault. Runs on its own thread so
/// the dashboard loop never blocks on approval or on the command itself.
fn spawn_gated_shell(
    escape: ShellEscape,
    cwd: std::path::PathBuf,
    shells: Arc<meh_orchestrator::shell_manager::ShellManager>,
    conversation: Arc<std::sync::Mutex<ConversationRunner>>,
    tx: Sender<TuiEvent>,
) {
    use meh_core::PermissionDecision;
    std::thread::spawn(move || {
        let ShellEscape {
            command,
            inline,
            decision,
        } = escape;
        let approved = match decision {
            PermissionDecision::Allow => true,
            PermissionDecision::Ask => {
                let (reply, answer) = mpsc::channel();
                tx.send(TuiEvent::ToolApproval {
                    name: "shell".into(),
                    arguments: serde_json::json!({ "command": command }).to_string(),
                    reply,
                })
                .is_ok()
                    && answer.recv().unwrap_or(false)
            }
            PermissionDecision::Deny => {
                let _ = tx.send(TuiEvent::Entry(TimelineEntry::Error(
                    "Shell command denied by permission policy (/permissions).".into(),
                )));
                return;
            }
        };
        if !approved {
            report(&tx, format!("Shell command not approved: {command}"));
            return;
        }
        let spawned = match conversation.try_lock() {
            Ok(guard) => shells.spawn(&command, &cwd, guard.engine.secrets()),
            Err(_) => shells.spawn(
                &command,
                &cwd,
                &meh_orchestrator::secrets::SecretVault::default(),
            ),
        };
        let info = match spawned {
            Ok(info) => info,
            Err(e) => {
                let _ = tx.send(TuiEvent::Entry(TimelineEntry::Error(format!(
                    "Could not start shell: {e}"
                ))));
                return;
            }
        };
        let _ = tx.send(TuiEvent::ShellsUpdated(shells.list()));
        if !inline {
            report(
                &tx,
                format!("Started background shell {}: {command} (/shells)", info.id),
            );
            return;
        }
        let started = std::time::Instant::now();
        let finished = loop {
            match shells.get(&info.id) {
                Some(current) if !current.status.is_active() => break Some(current),
                None => break None,
                Some(_) if started.elapsed() >= INLINE_SHELL_TIMEOUT => {
                    report(
                        &tx,
                        format!(
                            "`{command}` is still running after {}s — left running as {} (/shells).",
                            INLINE_SHELL_TIMEOUT.as_secs(),
                            info.id
                        ),
                    );
                    return;
                }
                Some(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        };
        let Some(done) = finished else {
            return;
        };
        let (output, cut) = tail_output(done.output.trim_end(), INLINE_SHELL_OUTPUT_CAP);
        let status = match done.status {
            meh_core::ShellStatus::Exited(code) => format!("exit {code}"),
            other => other.label().to_ascii_lowercase(),
        };
        let mut detail = format!("{command} · {status}");
        if cut || done.output_truncated {
            detail.push_str("\n…[earlier output truncated]");
        }
        if !output.is_empty() {
            detail.push('\n');
            detail.push_str(&output);
        }
        let _ = tx.send(TuiEvent::Entry(TimelineEntry::ToolCall {
            name: "shell".into(),
            detail,
        }));
        let _ = shells.remove_finished(&info.id);
        let _ = tx.send(TuiEvent::ShellsUpdated(shells.list()));
    });
}

fn start_oauth_worker(
    events: Sender<TuiEvent>,
    actions: Sender<DashboardAction>,
    work: impl FnOnce(Sender<TuiEvent>) -> anyhow::Result<()> + Send + 'static,
) {
    thread::spawn(move || {
        let result = work(events).map_err(|error| error.to_string());
        let _ = actions.send(DashboardAction::OAuthFinished(result));
    });
}

pub fn run_tui(config: AppConfig) -> anyhow::Result<()> {
    let show_summary = config.general.show_exit_summary;
    let active = config.active_model_ref();
    let active_model = active
        .as_ref()
        .map(|a| meh_core::format_model_ref(&a.provider_id, &a.model_id));
    let provider = active
        .as_ref()
        .map(|a| a.provider_id.as_str())
        .or(config.general.default_provider.as_deref())
        .unwrap_or("");
    let model = active.as_ref().map(|a| a.model_id.as_str()).unwrap_or("");
    let cwd = std::env::current_dir()?;
    let history = crate::session_history::SessionHistory::start(
        &meh_config::global_meh_dir().join("history.db"),
        &cwd,
        provider,
        model,
        "Interactive session",
    )?;
    let session_id = history.id();
    let (events_tx, events_rx) = mpsc::channel();
    let (actions_tx, actions_rx) = mpsc::channel();
    let worker_config = config.clone();
    let worker_actions = actions_tx.clone();
    thread::spawn(move || {
        if let Err(e) = dashboard_worker(
            worker_config,
            events_tx.clone(),
            actions_rx,
            worker_actions,
            session_id,
        ) {
            report(&events_tx, format!("Dashboard service: {e}"));
        }
    });
    let started = std::time::Instant::now();
    let result = meh_tui::run_tui_with_dashboard(config, events_rx, actions_tx);
    let duration = started.elapsed();
    let finish = history.finish();
    result?;
    finish?;
    if show_summary {
        // Usage lookup failures are non-fatal: print the summary without numbers.
        let summary = store(&meh_config::global_meh_dir().join("history.db"))
            .and_then(|db| db.session_usage_summary(&session_id.to_string()))
            .ok()
            .flatten();
        let input = crate::exit_summary::ExitSummaryInput {
            session_id: session_id.to_string(),
            cwd: cwd.display().to_string(),
            active_model,
            duration,
            summary,
            checkpoints: None,
        };
        println!();
        print!("{}", crate::exit_summary::format_exit_summary(&input));
    }
    Ok(())
}

fn dashboard_worker(
    mut config: AppConfig,
    tx: Sender<TuiEvent>,
    rx: Receiver<DashboardAction>,
    actions: Sender<DashboardAction>,
    session_id: uuid::Uuid,
) -> anyhow::Result<()> {
    let sessions = match crate::ipc_runtime::Sessions::start(&config, tx.clone(), session_id) {
        Ok(sessions) => Some(sessions),
        Err(error) => {
            report(&tx, format!("Session IPC unavailable: {error}"));
            None
        }
    };
    let cwd = std::env::current_dir()?;
    let conversation = Arc::new(std::sync::Mutex::new(ConversationRunner::new(
        &config, &cwd,
    )?));
    conversation
        .lock()
        .map_err(|_| anyhow::anyhow!("conversation lock poisoned"))?
        .engine
        .set_ui_style_sink(Arc::new(crate::ui_style_sink::ConfigFileUiStyleSink::new(
            meh_config::global_meh_dir().join("config.toml"),
            Some(tx.clone()),
        )));
    let mut oauth_pending = false;
    let mut permission_policy = config.effective_permissions();
    while let Some(updated) = dashboard_run(
        &config,
        &tx,
        &rx,
        &actions,
        &mut oauth_pending,
        &mut permission_policy,
        &conversation,
        sessions.as_ref(),
        session_id,
    )? {
        config = updated;
    }
    Ok(())
}
fn record_subagent_usage(
    path: &Path,
    session_id: uuid::Uuid,
    provider: &str,
    model: &str,
    usage: meh_core::TokenUsage,
) -> meh_core::Result<()> {
    store(path)?.record_token_event(&meh_storage::TokenUsageEvent {
        session_id: session_id.to_string(),
        provider_id: provider.into(),
        model_id: model.into(),
        estimated_cost_usd: meh_core::estimate_cost_usd(model, &usage),
        usage,
        covered_by_plan: false,
        recorded_at_unix: now(),
    })
}
fn preserve_permission_policy(config: &mut AppConfig, policy: &meh_core::PermissionPolicy) {
    config.set_permissions(policy.clone());
}
fn config_requires_restart(old: &AppConfig, new: &AppConfig) -> bool {
    format!("{:?}", old.providers) != format!("{:?}", new.providers)
        || old.general.live_recovery_polling_secs != new.general.live_recovery_polling_secs
        || old.general.config_watch_interval_secs != new.general.config_watch_interval_secs
        || format!("{:?}", old.sessions) != format!("{:?}", new.sessions)
        || format!("{:?}", old.orchestration) != format!("{:?}", new.orchestration)
        || format!("{:?}", old.skills) != format!("{:?}", new.skills)
}
/// Latest MCP reconnect requested, and the one whose clients are installed. A slow older
/// reconnect must never overwrite the result of a newer one.
static MCP_REQUESTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MCP_INSTALLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn connect_notice(tx: &Sender<TuiEvent>, ok: bool, message: impl Into<String>) {
    let _ = tx.send(TuiEvent::ConnectNotice {
        ok,
        message: message.into(),
    });
}

/// Hub snapshot; connection state is unknown while a turn holds the conversation.
fn connect_snapshot(
    global_dir: &Path,
    cwd: &Path,
    config: &AppConfig,
    conversation: &std::sync::Mutex<ConversationRunner>,
) -> meh_tui::ConnectSnapshot {
    let live = conversation.try_lock().ok().map(|guard| {
        guard
            .mcp
            .as_ref()
            .map(|m| m.0.tools().to_vec())
            .unwrap_or_default()
    });
    crate::connect_actions::build_snapshot(global_dir, cwd, config, live.as_deref())
}

fn send_connect_snapshot(
    tx: &Sender<TuiEvent>,
    global_dir: &Path,
    cwd: &Path,
    config: &AppConfig,
    conversation: &std::sync::Mutex<ConversationRunner>,
) {
    let snapshot = connect_snapshot(global_dir, cwd, config, conversation);
    let _ = tx.send(TuiEvent::ConnectUpdated(Box::new(snapshot)));
}

/// Handles a background worker needs to replace the live MCP clients.
#[derive(Clone)]
struct McpReconnect {
    conversation: Arc<std::sync::Mutex<ConversationRunner>>,
    cwd: std::path::PathBuf,
    tx: Sender<TuiEvent>,
    actions: Sender<DashboardAction>,
}

impl McpReconnect {
    /// Connect the configured servers and swap them in. `drop_first` disconnects the old
    /// clients up front so a removed server cannot stay callable if reconnecting fails.
    /// Returns `None` when a newer reconnect superseded this one.
    fn connect(&self, generation: u64, drop_first: bool) -> anyhow::Result<Option<String>> {
        use std::sync::atomic::Ordering::SeqCst;
        let lock = || {
            self.conversation
                .lock()
                .map_err(|_| anyhow::anyhow!("conversation state lock poisoned"))
        };
        if drop_first {
            let old = {
                let mut guard = lock()?;
                if MCP_INSTALLED.load(SeqCst) < generation {
                    guard.cli_mcp_json = None;
                    guard.mcp.take()
                } else {
                    None
                }
            };
            drop(old);
        }
        let servers = merged_mcp_servers(&self.cwd, Default::default())?;
        let count = servers.len();
        let cli_mcp_json = build_cli_mcp_config_json(&servers);
        // Started without the conversation lock: discovery can take a long time.
        let clients = if servers.is_empty() {
            None
        } else {
            Some(McpTools(
                meh_protocol::mcp_client::Clients::start_in_directory(
                    servers,
                    Some(self.cwd.clone()),
                )?,
            ))
        };
        let tools = clients.as_ref().map_or(0, |c| c.0.tools().len());
        let mut guard = lock()?;
        if MCP_REQUESTED.load(SeqCst) != generation {
            drop(guard);
            return Ok(None);
        }
        let old = std::mem::replace(&mut guard.mcp, clients);
        guard.cli_mcp_json = cli_mcp_json;
        MCP_INSTALLED.store(generation, SeqCst);
        drop(guard);
        drop(old);
        Ok(Some(format!(
            "Reconnected {count} MCP servers ({tools} tools)"
        )))
    }

    fn next_generation() -> u64 {
        MCP_REQUESTED.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }

    fn run(&self, generation: u64, drop_first: bool) {
        match self.connect(generation, drop_first) {
            Ok(Some(message)) => connect_notice(&self.tx, true, message),
            Ok(None) => return,
            Err(error) => connect_notice(
                &self.tx,
                false,
                format!(
                    "MCP reconnect failed ({}): {}",
                    if drop_first {
                        "MCP tools stay disconnected until a reconnect succeeds"
                    } else {
                        "previous connections kept"
                    },
                    crate::connect_actions::safe_text(&error.to_string())
                ),
            ),
        }
        // The loop owns the current configuration, so it builds the follow-up snapshot.
        let _ = self.actions.send(DashboardAction::RefreshConnect);
    }

    fn spawn(&self, drop_first: bool) {
        let worker = self.clone();
        // Numbered here so that generations follow the order of the requests.
        let generation = Self::next_generation();
        thread::spawn(move || worker.run(generation, drop_first));
    }
}

/// Spawn `meh --acp` and perform a real `initialize` handshake. When that fails, the
/// in-process server is checked too, to tell a launch problem from a protocol problem.
fn acp_bridge_test(config: AppConfig) -> meh_tui::ConnectTestResult {
    let start = std::time::Instant::now();
    let describe = |r: &meh_protocol::acp::AcpHandshakeReport| {
        crate::connect_actions::safe_text(&format!(
            "ACP v{} · agent {} {} · mcp_http={}",
            r.protocol_version,
            r.agent_name.as_deref().unwrap_or("unknown"),
            r.agent_version.as_deref().unwrap_or("unknown"),
            r.mcp_http
        ))
    };
    let spawned = (|| -> anyhow::Result<meh_protocol::acp::AcpHandshakeReport> {
        let exe = std::env::current_exe()?.canonicalize()?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(meh_protocol::acp::handshake_command(
                &exe,
                &["--acp".into()],
                Duration::from_secs(15),
            ))
    })();
    match spawned {
        Ok(report) => meh_tui::ConnectTestResult {
            ok: true,
            message: describe(&report),
            elapsed_ms: Some(report.elapsed_ms),
        },
        Err(error) => {
            let fallback = match acp_self_test_in_process(config) {
                Ok(report) => format!("in-process fallback succeeded: {}", describe(&report)),
                Err(e) => format!(
                    "in-process fallback also failed: {}",
                    crate::connect_actions::safe_text(&e.to_string())
                ),
            };
            meh_tui::ConnectTestResult {
                ok: false,
                message: format!(
                    "could not handshake with spawned `meh --acp`: {}; {fallback}",
                    crate::connect_actions::safe_text(&error.to_string())
                ),
                elapsed_ms: Some(start.elapsed().as_millis().min(u64::MAX as u128) as u64),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dashboard_run(
    config: &AppConfig,
    tx: &Sender<TuiEvent>,
    rx: &Receiver<DashboardAction>,
    actions: &Sender<DashboardAction>,
    oauth_pending: &mut bool,
    permission_policy: &mut meh_core::PermissionPolicy,
    conversation: &Arc<std::sync::Mutex<ConversationRunner>>,
    sessions: Option<&crate::ipc_runtime::Sessions>,
    session_id: uuid::Uuid,
) -> anyhow::Result<Option<AppConfig>> {
    let mut config = config.clone();
    let dir = meh_config::global_meh_dir();
    let db = store(&dir.join("history.db"))?;
    let snapshot_path = LastSessionSnapshot::default_path();
    let previous = LastSessionSnapshot::load(&snapshot_path)?;
    let acp_decision = Arc::new(std::sync::atomic::AtomicU8::new(
        acp_approval::encode_decision(permission_policy.acp_decision()),
    ));
    let mut adapters: Vec<Arc<Adapter>> = Vec::new();
    let mut unavailable = HashMap::new();
    for cfg in config.providers.iter().filter(|c| c.enabled) {
        let permissions = Arc::new(acp_approval::TuiPermissionHandler::new(
            tx.clone(),
            acp_decision.clone(),
        ));
        match Adapter::new_with_permissions(cfg.clone(), permissions) {
            Ok(a) => {
                a.adapter().set_effort(config.general.reasoning_effort);
                adapters.push(Arc::new(a));
            }
            Err(e) => {
                unavailable.insert(
                    cfg.id.clone(),
                    ProviderStatus::Offline {
                        reason: e.to_string(),
                    },
                );
            }
        }
    }
    let refs = adapters
        .iter()
        .map(|a| Provider {
            adapter: a.adapter(),
            tracker: a.tracker(),
        })
        .collect();
    let sink = Sink(&db);
    let mut service = UsageService::new(refs, &sink);
    service.restore_inference_limits(&previous);
    let (recovery_tx, recovery_rx) = mpsc::channel();
    service.subscribe(recovery_tx);
    let mut data = DashboardData::default();
    let mut first = true;
    let mut force_usage = false;
    enum TurnOutcome {
        Completed {
            provider_id: String,
            model_id: String,
            kind: ProviderKind,
            usage: meh_core::TokenUsage,
        },
        RateLimited {
            provider_id: String,
            retry_after_secs: Option<u64>,
        },
    }
    let (turn_done_tx, turn_done_rx) = mpsc::channel::<TurnOutcome>();
    let mut active_turn: Option<(
        Arc<std::sync::atomic::AtomicBool>,
        Arc<std::sync::atomic::AtomicBool>,
    )> = None;
    let cwd = std::env::current_dir()?;
    let mcp_reconnect = McpReconnect {
        conversation: conversation.clone(),
        cwd: cwd.clone(),
        tx: tx.clone(),
        actions: actions.clone(),
    };
    use meh_orchestrator::subagents::SubagentSpawner;
    let shells = Arc::new(meh_orchestrator::shell_manager::ShellManager::new());
    let registry = Arc::new(meh_orchestrator::subagents::SubagentRegistry::new(
        config.orchestration.max_parallel_subagents,
    ));
    let spawner = Arc::new(RuntimeSubagentSpawner {
        registry: registry.clone(),
        config: config.clone(),
        cwd: cwd.clone(),
        db: dir.join("history.db"),
        session: session_id,
        tx: tx.clone(),
    });
    if let Ok(mut guard) = conversation.lock() {
        guard.engine.set_shell_manager(shells.clone());
        guard.engine.set_subagent_spawner(spawner.clone());
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pump = {
        let stop = stop.clone();
        let shells = shells.clone();
        let registry = registry.clone();
        let tx = tx.clone();
        thread::spawn(move || {
            let (mut sv, mut av) = (u64::MAX, u64::MAX);
            while !stop.load(std::sync::atomic::Ordering::Acquire) {
                let list = shells.list();
                let v = shells.version();
                if v != sv {
                    sv = v;
                    let _ = tx.send(TuiEvent::ShellsUpdated(list));
                }
                let v = registry.version();
                if v != av {
                    av = v;
                    let _ = tx.send(TuiEvent::SubagentsUpdated(registry.list()));
                }
                thread::sleep(Duration::from_millis(250));
            }
        })
    };
    let _pump = TaskPump {
        stop,
        thread: Some(pump),
        shells: shells.clone(),
    };
    let interval = Duration::from_secs(config.general.live_recovery_polling_secs.max(1));
    let watch_interval = (config.general.config_watch_interval_secs > 0)
        .then(|| Duration::from_secs(config.general.config_watch_interval_secs));
    let wait_timeout = watch_interval.map_or(interval, |w| interval.min(w));
    let mut last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
    let mut last_config_check = std::time::Instant::now();
    let mut last_config_error: Option<String> = None;
    let mut refresh_conversation = true;
    // A config rebuild requested while a turn is in flight waits for that turn to finish, so
    // its completion accounting and Esc-interrupt tracking stay owned by this loop.
    let mut pending_restart: Option<AppConfig> = None;
    loop {
        let turn_idle = active_turn
            .as_ref()
            .is_none_or(|(_, emitted)| emitted.load(std::sync::atomic::Ordering::Acquire));
        if refresh_conversation {
            if let Ok(mut guard) = conversation.try_lock() {
                guard.engine.set_policy(permission_policy.clone());
                guard.engine.set_remotes(config.remotes.clone());
                guard
                    .engine
                    .set_web_search_config(config.web_search.clone());
                let registry =
                    meh_config::skills::SkillRegistry::discover(Some(&cwd), &config.skills);
                guard.system_prompt = skill_prompt(&registry, &[]);
                refresh_conversation = false;
            }
        }
        for outcome in turn_done_rx.try_iter() {
            match outcome {
                TurnOutcome::Completed {
                    provider_id,
                    model_id,
                    kind,
                    usage,
                } => {
                    service.confirm_inference_recovery(&provider_id, now())?;
                    db.record_token_event(&meh_storage::TokenUsageEvent {
                        session_id: session_id.to_string(),
                        provider_id,
                        estimated_cost_usd: meh_core::estimate_cost_usd(&model_id, &usage),
                        model_id,
                        usage,
                        covered_by_plan: meh_core::is_plan_covered_kind(kind),
                        recorded_at_unix: now(),
                    })?;
                }
                TurnOutcome::RateLimited {
                    provider_id,
                    retry_after_secs,
                } => {
                    service.observe_rate_limit(&provider_id, retry_after_secs, now());
                }
            }
        }
        if turn_idle {
            if let Some(updated) = pending_restart.take() {
                return Ok(Some(updated));
            }
        }
        let captured_at = now();
        let readings = service.poll_with_options(captured_at, std::mem::take(&mut force_usage))?;
        data.statuses = unavailable.clone();
        data.usage.clear();
        data.usage_meta.clear();
        if first {
            data.startup =
                service.startup_report_for_readings(&previous, &readings, captured_at)?;
        }
        for reading in readings {
            data.usage_meta.insert(
                reading.provider_id.clone(),
                meh_tui::dashboard::UsageMeta {
                    fetched_at_unix: reading.usage_fetched_at_unix,
                    stale: reading.usage_stale,
                    error: reading.usage_error.map(|e| {
                        e.lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(160)
                            .collect()
                    }),
                    backoff_until_unix: reading.usage_backoff_until_unix,
                },
            );
            data.statuses.insert(reading.provider_id, reading.status);
            if let Some(usage) = reading.usage {
                data.usage.push(usage);
            }
        }
        for (id, status) in &data.statuses {
            db.upsert_provider_status(id, status, now())?;
        }
        if first {
            for adapter in &adapters {
                if let Ok(models) = adapter.adapter().list_models() {
                    data.models.insert(adapter.adapter().id().into(), models);
                }
            }
        }
        first = false;
        for alert in recovery_rx.try_iter() {
            let _ = tx.send(TuiEvent::Recovery(alert));
        }
        data.history = db.history_summary()?;
        data.history_models = db.usage_by_model()?;
        data.history_daily = db.daily_usage()?;
        data.reset_events = db.list_reset_events(None, None, 500)?;
        let saved_at = now();
        let saved = LastSessionSnapshot {
            captured_at_unix: saved_at,
            statuses: service.snapshot_statuses(data.statuses.clone(), saved_at),
        };
        saved.save(&snapshot_path)?;
        if tx.send(TuiEvent::Dashboard(data.clone())).is_err() {
            break;
        }
        match rx.recv_timeout(wait_timeout) {
            Ok(DashboardAction::Interrupt) => {
                if let Some((cancel, emitted)) = active_turn.take() {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                    if !emitted.swap(true, std::sync::atomic::Ordering::AcqRel) {
                        report(tx, "Interrupted.");
                        let _ = tx.send(TuiEvent::TurnFinished { interrupted: true });
                    }
                }
            }
            Ok(DashboardAction::ClearConversation) => {
                if let Ok(mut guard) = conversation.try_lock() {
                    guard.history.clear();
                    for a in &adapters {
                        a.adapter().reset_session();
                    }
                    report(tx, "Conversation history cleared.");
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::SetPermissionPolicy(policy)) => {
                if let Ok(mut guard) = conversation.try_lock() {
                    guard.engine.set_policy(policy.clone());
                }
                acp_decision.store(
                    acp_approval::encode_decision(policy.acp_decision()),
                    std::sync::atomic::Ordering::Release,
                );
                *permission_policy = policy;
                refresh_conversation = true;
                last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
            }
            Ok(DashboardAction::SetEffort(effort)) => {
                config.general.reasoning_effort = effort;
                for a in &adapters {
                    a.adapter().set_effort(effort);
                }
                if let Ok(mut guard) = conversation.try_lock() {
                    guard.effort = effort;
                }
                last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
            }
            Ok(DashboardAction::SelectModel { .. }) => {
                last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
            }
            Ok(DashboardAction::ReloadConfig { validate_only }) => {
                match load_and_validate_config(&cwd) {
                    Ok((updated, warnings)) => {
                        last_config_error = None;
                        last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
                        let summary = format!(
                            "{} providers · {} · watch={}s (auto-reload={})",
                            updated.providers.len(),
                            updated.effective_permissions().display_badge(),
                            updated.general.config_watch_interval_secs,
                            updated.general.auto_reload_config
                        );
                        if !warnings.is_empty() {
                            report(tx, format!("Config warnings:\n- {}", warnings.join("\n- ")));
                        }
                        if validate_only {
                            report(tx, format!("Config is valid ({summary})."));
                        } else {
                            *permission_policy = updated.effective_permissions();
                            let _ = tx.send(TuiEvent::ConfigReloaded(updated.clone()));
                            report(tx, format!("Config reloaded ({summary})."));
                            return Ok(Some(updated));
                        }
                    }
                    Err(err_text) => {
                        let _ = tx.send(TuiEvent::ConfigValidationAlert(err_text.clone()));
                        report(
                            tx,
                            format!(
                                "Config validation failed (keeping current config):\n{err_text}"
                            ),
                        );
                    }
                }
            }
            Ok(DashboardAction::RefreshSecrets) => {
                if let Ok(guard) = conversation.try_lock() {
                    let _ = tx.send(TuiEvent::Secrets(guard.engine.secrets().list_metadata()));
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::SaveSecret(submission)) => {
                if let Ok(mut guard) = conversation.try_lock() {
                    match guard.engine.secrets_mut().store(
                        &submission.name,
                        &submission.value,
                        submission.scope,
                        submission.delivery,
                        &submission.prompt,
                    ) {
                        Ok(meta) => {
                            let _ =
                                tx.send(TuiEvent::Secrets(guard.engine.secrets().list_metadata()));
                            report(
                                tx,
                                format!(
                                    "Secret '{}' saved ({} · ${}). Value is never exposed to agents.",
                                    meta.name,
                                    meta.scope.short_label(),
                                    meta.env_var
                                ),
                            );
                        }
                        Err(error) => report(tx, format!("Could not save secret: {error}")),
                    }
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::DeleteSecret { name }) => {
                if let Ok(mut guard) = conversation.try_lock() {
                    match guard.engine.secrets_mut().delete(&name) {
                        Ok(true) => {
                            let _ =
                                tx.send(TuiEvent::Secrets(guard.engine.secrets().list_metadata()));
                            report(tx, format!("Secret '{name}' deleted."));
                        }
                        Ok(false) => report(tx, format!("Secret '{name}' was not found.")),
                        Err(error) => report(tx, format!("Could not delete secret: {error}")),
                    }
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::RefreshSessions) => match sessions {
                Some(sessions) => match sessions.discover() {
                    Ok(list) => {
                        let _ = tx.send(TuiEvent::Sessions(list));
                    }
                    Err(error) => report(tx, format!("Session discovery failed: {error}")),
                },
                None => report(tx, "Session IPC is unavailable."),
            },
            Ok(DashboardAction::SendSession { id, text }) => match sessions {
                Some(sessions) => match sessions.send(&id, text) {
                    Ok(()) => report(tx, format!("Message sent to session {id}.")),
                    Err(error) => report(tx, format!("Session message failed: {error}")),
                },
                None => report(tx, "Session IPC is unavailable."),
            },
            Ok(DashboardAction::StartGoal {
                objective,
                verification,
            }) => {
                let config = config.clone();
                let events = tx.clone();
                thread::spawn(move || {
                    if let Err(error) =
                        run_goal(config, objective, verification, Some(events.clone()))
                    {
                        report(&events, format!("Goal stopped: {error}"));
                    }
                });
            }
            Ok(DashboardAction::ResumeGoal { id }) => match uuid::Uuid::parse_str(&id) {
                Ok(id) => {
                    let config = config.clone();
                    let events = tx.clone();
                    thread::spawn(move || {
                        if let Err(error) = resume_goal(config, id, Some(events.clone())) {
                            report(&events, format!("Goal stopped: {error}"));
                        }
                    });
                }
                Err(_) => report(tx, "Invalid goal ID."),
            },
            Ok(DashboardAction::RecordExternalTicket {
                provider_id,
                label,
                note,
            }) => {
                match record_external_ticket_in_store(
                    &config,
                    &db,
                    &provider_id,
                    &label,
                    &note,
                    now(),
                ) {
                    Ok(event) => {
                        let _ = tx.send(TuiEvent::Reset(event));
                        report(
                            tx,
                            "External ticket use recorded. No provider reset was triggered.",
                        );
                    }
                    Err(error) => report(tx, format!("Could not record ticket use: {error}")),
                }
            }
            Ok(DashboardAction::ShowDiff) => {
                if let Ok(guard) = conversation.try_lock() {
                    report(
                        tx,
                        guard
                            .engine
                            .diff()
                            .unwrap_or_else(|| "No file changes to show.".into()),
                    );
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::Undo) => {
                if let Ok(mut guard) = conversation.try_lock() {
                    use meh_orchestrator::tools::PermissionDecision;
                    let decision = guard.engine.decision_for("write_file");
                    let approved = match decision {
                        Some(PermissionDecision::Allow) => true,
                        Some(PermissionDecision::Ask) => {
                            let (reply, answer) = mpsc::channel();
                            tx.send(TuiEvent::ToolApproval {
                                name: "undo".into(),
                                arguments: "Restore the most recent file checkpoint".into(),
                                reply,
                            })
                            .is_ok()
                                && answer.recv().unwrap_or(false)
                        }
                        _ => false,
                    };
                    match guard.engine.undo(approved) {
                        Ok(()) => report(tx, "Last file change undone."),
                        Err(error) => report(tx, format!("Undo failed: {error}")),
                    }
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::RefreshUsage) => {
                force_usage = true;
                continue;
            }
            Ok(DashboardAction::UseResetTicket {
                provider_id,
                ticket_id,
            }) => match service
                .prepare_reset(&provider_id, &ticket_id)
                .and_then(|c| service.execute_reset(&c, now()))
            {
                Ok(_) => report(tx, "Reset ticket executed and recorded."),
                Err(e) => report(tx, format!("Reset ticket failed: {e}")),
            },
            Ok(DashboardAction::InspectSession(id)) => match db.get_session(&id)? {
                Some(s) => report(
                    tx,
                    format!(
                        "Session {} · {} · {} / {} · {}",
                        s.id, s.title, s.default_provider, s.default_model, s.cwd
                    ),
                ),
                None => report(tx, "Session not found."),
            },
            Ok(DashboardAction::LoginTemplate(3)) => {
                if *oauth_pending {
                    report(tx, "ChatGPT sign-in is already in progress.");
                } else {
                    *oauth_pending = true;
                    let events = tx.clone();
                    let actions = actions.clone();
                    start_oauth_worker(events, actions, |events| {
                        crate::oauth_login::login_with(|url, opened| {
                            let msg = if opened {
                                format!(
                                    "Opened your browser to sign in with ChatGPT (waiting up to five minutes).\nIf it did not open, visit:\n{url}"
                                )
                            } else {
                                format!(
                                    "Open this link in your browser to sign in with ChatGPT (waiting up to five minutes):\n{url}"
                                )
                            };
                            events
                                .send(TuiEvent::Entry(TimelineEntry::System(msg)))
                                .map_err(|_| anyhow::anyhow!("TUI disconnected"))?;
                            Ok(())
                        })
                    });
                }
            }
            Ok(DashboardAction::OAuthFinished(result)) => {
                if !*oauth_pending {
                    continue;
                }
                *oauth_pending = false;
                match result {
                    Ok(()) => {
                        let mut updated = AppConfig::load_from_path(&dir.join("config.toml"))?;
                        preserve_permission_policy(&mut updated, permission_policy);
                        let provider = updated
                            .providers
                            .iter()
                            .find(|p| p.id == "chatgpt")
                            .ok_or_else(|| {
                                anyhow::anyhow!("ChatGPT provider registration missing")
                            })?;
                        let _ = tx.send(TuiEvent::OAuthProviderConfigured(provider.clone()));
                        report(tx, "ChatGPT connected. Select a model using /model.");
                        return Ok(Some(updated));
                    }
                    Err(error) => report(tx, format!("ChatGPT sign-in failed: {error}")),
                }
            }
            // Only ChatGPT OAuth (3) has a background flow; every other template is a
            // `/login` form submitted as `RegisterProvider`.
            Ok(DashboardAction::LoginTemplate(index)) => report(
                tx,
                format!("Login template {index} is configured through the /login form."),
            ),
            Ok(DashboardAction::RegisterProvider(form)) => match register_provider(&form) {
                Ok((mut updated, provider)) => {
                    preserve_permission_policy(&mut updated, permission_policy);
                    let _ = tx.send(TuiEvent::ProviderConfigured(provider));
                    return Ok(Some(updated));
                }
                Err(error) => {
                    let _ = tx.send(TuiEvent::LoginError(error.to_string()));
                }
            },
            Ok(DashboardAction::ApplyConfig(applied)) => {
                let updated = *applied.0;
                let policy = updated.effective_permissions();
                if let Ok(mut guard) = conversation.try_lock() {
                    guard.engine.set_policy(policy.clone());
                    guard.effort = updated.general.reasoning_effort;
                    guard.cli_tool_mode = updated.general.cli_tool_mode;
                }
                acp_decision.store(
                    acp_approval::encode_decision(policy.acp_decision()),
                    std::sync::atomic::Ordering::Release,
                );
                *permission_policy = policy;
                refresh_conversation = true;
                last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
                last_config_error = None;
                let busy = active_turn.as_ref().is_some_and(|(_, emitted)| {
                    !emitted.load(std::sync::atomic::Ordering::Acquire)
                });
                if config_requires_restart(&config, &updated) {
                    if !busy {
                        return Ok(Some(updated));
                    }
                    pending_restart = Some(updated.clone());
                } else if let Some(pending) = pending_restart.as_mut() {
                    // Keep a queued rebuild in sync with later non-structural edits.
                    *pending = updated.clone();
                }
                config = updated;
            }
            Ok(DashboardAction::Complete {
                provider_id,
                model_id,
                prompt,
            }) => {
                if let Some((prev_cancel, prev_emitted)) = active_turn.take() {
                    prev_cancel.store(true, std::sync::atomic::Ordering::Release);
                    prev_emitted.store(true, std::sync::atomic::Ordering::Release);
                }
                if let Some(adapter) = adapters
                    .iter()
                    .find(|a| a.adapter().id() == provider_id)
                    .cloned()
                {
                    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    active_turn = Some((cancel.clone(), emitted.clone()));
                    let _ = tx.send(TuiEvent::Activity(format!(
                        "Thinking ({provider_id}:{model_id})…"
                    )));
                    let conv = conversation.clone();
                    let events_tx = tx.clone();
                    let done_tx = turn_done_tx.clone();
                    let remotes = config.remotes.clone();
                    let turn_policy = permission_policy.clone();
                    let turn_effort = config.general.reasoning_effort;
                    let turn_cli_tool_mode = config.general.cli_tool_mode;
                    thread::spawn(move || {
                        let kind = adapter.adapter().kind();
                        adapter.adapter().set_effort(turn_effort);
                        let outcome = match conv.lock() {
                            Ok(mut guard) => {
                                // Always sync latest permission policy, effort, CLI tool mode, and remotes before each turn.
                                guard.engine.set_policy(turn_policy);
                                guard.effort = turn_effort;
                                guard.cli_tool_mode = turn_cli_tool_mode;
                                guard.engine.set_remotes(remotes);
                                guard.complete_controlled(
                                    adapter.adapter(),
                                    &model_id,
                                    &prompt,
                                    Some(&events_tx),
                                    Some(&cancel),
                                )
                            }
                            Err(_) => {
                                Err(MehError::Config("conversation state lock poisoned".into()))
                            }
                        };
                        let cancelled = cancel.load(std::sync::atomic::Ordering::Acquire);
                        match outcome {
                            Ok(response) if !cancelled => {
                                let _ = done_tx.send(TurnOutcome::Completed {
                                    provider_id,
                                    model_id,
                                    kind,
                                    usage: response.usage,
                                });
                                if !emitted.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                    let _ = events_tx
                                        .send(TuiEvent::TurnFinished { interrupted: false });
                                }
                            }
                            Ok(_) | Err(MehError::Interrupted) => {
                                if !emitted.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                    let _ = events_tx
                                        .send(TuiEvent::TurnFinished { interrupted: true });
                                }
                            }
                            Err(e) if !cancelled => {
                                if let MehError::RateLimited {
                                    retry_after_secs, ..
                                } = &e
                                {
                                    let _ = done_tx.send(TurnOutcome::RateLimited {
                                        provider_id,
                                        retry_after_secs: *retry_after_secs,
                                    });
                                }
                                report(&events_tx, format!("Completion failed: {e}"));
                                if !emitted.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                    let _ = events_tx
                                        .send(TuiEvent::TurnFinished { interrupted: false });
                                }
                            }
                            Err(_) => {}
                        }
                    });
                } else {
                    report(tx, "Selected provider is unavailable.");
                    let _ = tx.send(TuiEvent::TurnFinished { interrupted: false });
                }
            }
            Ok(DashboardAction::ShowSkills { reload }) => {
                let registry =
                    meh_config::skills::SkillRegistry::discover(Some(&cwd), &config.skills);
                if reload {
                    if let Ok(mut guard) = conversation.try_lock() {
                        guard.system_prompt = skill_prompt(&registry, &[]);
                        report(tx, "Skills reloaded");
                    } else {
                        report(
                            tx,
                            "Agent is currently working — press Esc to interrupt first.",
                        );
                    }
                }
                report(tx, dashboard_actions::skills(&registry));
            }
            Ok(DashboardAction::ShowContext) => {
                let registry =
                    meh_config::skills::SkillRegistry::discover(Some(&cwd), &config.skills);
                let badge = permission_policy.display_badge();
                if let Ok(guard) = conversation.try_lock() {
                    report(tx, dashboard_actions::context(&registry, &guard, &badge));
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::ShowStatus) => {
                // Never block on the conversation lock: MCP tool counts are marked busy instead.
                let guard = conversation.try_lock().ok();
                let session = match db.session_usage_summary(&session_id.to_string()) {
                    Ok(Some(summary)) => Some(dashboard_actions::SessionUsage {
                        requests: summary.requests,
                        input_tokens: summary.totals.tokens.input_tokens,
                        output_tokens: summary.totals.tokens.output_tokens,
                        estimated_cost_usd: summary.totals.estimated_cost_usd,
                        plan_covered_requests: summary.totals.plan_covered_requests,
                    }),
                    Ok(None) => Some(Default::default()),
                    Err(_) => None,
                };
                let input = dashboard_actions::StatusInput {
                    model: config
                        .active_model_ref()
                        .map(|m| meh_core::format_model_ref(&m.provider_id, &m.model_id)),
                    permission_mode: permission_policy.mode.display_name().into(),
                    permission_overrides: permission_policy.override_count(),
                    effort: config.general.reasoning_effort.canonical_name().into(),
                    cli_tool_mode: config.general.cli_tool_mode.canonical_name().into(),
                    cwd: cwd.display().to_string(),
                    git: meh_tui::git_info::read_git_info(&cwd),
                    session,
                    mcp_servers: merged_mcp_servers(&cwd, Default::default())
                        .ok()
                        .map(|servers| servers.keys().cloned().collect()),
                    mcp_tools: guard
                        .as_ref()
                        .map(|runner| runner.mcp.as_ref().map_or(0, |m| m.0.tools().len())),
                    skills: meh_config::skills::SkillRegistry::discover(Some(&cwd), &config.skills)
                        .skills
                        .len(),
                    usage: data.usage.clone(),
                    now_unix: now(),
                    utc_offset_secs: meh_providers::local_time::local_utc_offset_secs(),
                };
                report(tx, dashboard_actions::status_card(&input));
            }
            Ok(DashboardAction::CompactConversation) => {
                if let Ok(mut guard) = conversation.try_lock() {
                    let before = guard.history.len();
                    guard.history =
                        dashboard_actions::compact_messages(std::mem::take(&mut guard.history), 8)
                            .0;
                    let after = guard.history.len();
                    if before == after {
                        report(tx, "Nothing to compact.");
                    } else {
                        report(
                            tx,
                            format!("Conversation compacted: {before} → {after} messages."),
                        );
                    }
                } else {
                    report(
                        tx,
                        "Agent is currently working — press Esc to interrupt first.",
                    );
                }
            }
            Ok(DashboardAction::ShowMcp) => match merged_mcp_servers(&cwd, Default::default()) {
                Ok(servers) => {
                    if let Ok(guard) = conversation.try_lock() {
                        report(tx, dashboard_actions::mcp(&servers, &guard));
                    } else {
                        report(
                            tx,
                            "Agent is currently working — press Esc to interrupt first.",
                        );
                    }
                }
                Err(e) => report(tx, format!("Failed to load MCP configuration: {e}")),
            },
            Ok(DashboardAction::ShowAcp) => {
                report(tx, dashboard_actions::providers(&config, &data, true))
            }
            Ok(DashboardAction::ShowAgents) => {
                report(tx, dashboard_actions::providers(&config, &data, false))
            }
            Ok(DashboardAction::ShowGoals) => match db.list_goals() {
                Ok(goals) => {
                    let goals: Vec<_> = goals
                        .into_iter()
                        .filter(|g| {
                            cwd.join(".meh/goals")
                                .join(format!("{}.json", g.id))
                                .is_file()
                        })
                        .collect();
                    report(tx, dashboard_actions::goals(&goals));
                }
                Err(e) => report(tx, format!("Could not load goals: {e}")),
            },
            Ok(DashboardAction::RunSubagent {
                provider_id,
                model_id,
                prompt,
                role,
                worktree,
            }) => {
                match spawner.spawn(meh_orchestrator::SubagentRequest {
                    provider_id,
                    model_id,
                    prompt,
                    role: role.unwrap_or_else(|| "worker".into()),
                    isolated_worktree: worktree,
                }) {
                    Ok(info) => report(tx, format!("Subagent {} started.", info.id)),
                    Err(e) => report(tx, format!("Could not start subagent: {e}")),
                }
            }
            Ok(DashboardAction::CancelSubagent { id }) => {
                if let Err(e) = spawner.cancel(&id) {
                    report(tx, e);
                }
            }
            Ok(DashboardAction::RemoveSubagent { id }) => {
                if let Err(e) = registry.remove_finished(&id) {
                    report(tx, e);
                }
                let _ = tx.send(TuiEvent::SubagentsUpdated(registry.list()));
            }
            Ok(DashboardAction::InsertSubagentResult { id }) => {
                if let Some(info) = registry.get(&id) {
                    report(tx, format!("[subagent {}]\n{}", info.id, info.output));
                }
            }
            Ok(DashboardAction::RefreshSubagents) => {
                let _ = tx.send(TuiEvent::SubagentsUpdated(registry.list()));
            }
            Ok(DashboardAction::RunShell { command }) => {
                spawn_gated_shell(
                    ShellEscape {
                        command,
                        inline: false,
                        decision: shell_escape_decision(permission_policy),
                    },
                    cwd.clone(),
                    shells.clone(),
                    conversation.clone(),
                    tx.clone(),
                );
            }
            Ok(DashboardAction::RunInlineShell { command }) => {
                spawn_gated_shell(
                    ShellEscape {
                        command,
                        inline: true,
                        decision: shell_escape_decision(permission_policy),
                    },
                    cwd.clone(),
                    shells.clone(),
                    conversation.clone(),
                    tx.clone(),
                );
            }
            Ok(DashboardAction::ShellInput { id, input }) => {
                if let Err(e) = shells.send_input(&id, &input) {
                    report(tx, e);
                }
                let _ = tx.send(TuiEvent::ShellsUpdated(shells.list()));
            }
            Ok(DashboardAction::KillShell { id }) => {
                if let Err(e) = shells.kill(&id) {
                    report(tx, e);
                }
                let _ = tx.send(TuiEvent::ShellsUpdated(shells.list()));
            }
            Ok(DashboardAction::RemoveShell { id }) => {
                if let Err(e) = shells.remove_finished(&id) {
                    report(tx, e);
                }
                let _ = tx.send(TuiEvent::ShellsUpdated(shells.list()));
            }
            Ok(DashboardAction::RefreshShells) => {
                let _ = tx.send(TuiEvent::ShellsUpdated(shells.list()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(watch) = watch_interval {
                    if last_config_check.elapsed() >= watch {
                        last_config_check = std::time::Instant::now();
                        let current_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
                        if current_fp != last_config_fp {
                            last_config_fp = current_fp;
                            match load_and_validate_config(&cwd) {
                                Ok((updated, warnings)) => {
                                    last_config_error = None;
                                    if !warnings.is_empty() {
                                        report(
                                            tx,
                                            format!(
                                                "Config watch warnings:\n- {}",
                                                warnings.join("\n- ")
                                            ),
                                        );
                                    }
                                    if config.general.auto_reload_config {
                                        *permission_policy = updated.effective_permissions();
                                        let _ = tx.send(TuiEvent::ConfigReloaded(updated.clone()));
                                        report(tx, "Config changed on disk and was auto-reloaded.");
                                        return Ok(Some(updated));
                                    } else {
                                        report(
                                            tx,
                                            "Config changed on disk and passed validation — run /reload to apply.",
                                        );
                                    }
                                }
                                Err(err_text) => {
                                    if last_config_error.as_deref() != Some(err_text.as_str()) {
                                        last_config_error = Some(err_text.clone());
                                        let _ = tx.send(TuiEvent::ConfigValidationAlert(
                                            err_text.clone(),
                                        ));
                                        report(
                                            tx,
                                            format!(
                                                "Periodic config validation failed (keeping current config):\n{err_text}"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(DashboardAction::WebSearch(search)) => {
                let query = search.query.clone();
                let request = crate::search_commands::tui_request(search);
                let search_config = config.web_search.clone();
                let tx = tx.clone();
                thread::spawn(move || {
                    match meh_orchestrator::web_search::search_with_store(
                        &search_config,
                        Some(&KeyringCredentialStore::new()),
                        &request,
                    ) {
                        Ok(response) => {
                            let _ = tx.send(TuiEvent::WebSearchResult {
                                query,
                                text: response.to_text(),
                            });
                        }
                        Err(error) => {
                            let _ = tx.send(TuiEvent::WebSearchError {
                                query,
                                message: error.to_string(),
                            });
                        }
                    }
                });
            }
            Ok(DashboardAction::SelfUpdate(update)) => {
                let tx = tx.clone();
                thread::spawn(move || match crate::update_commands::run_from_tui(update) {
                    Ok(report) => {
                        let _ = tx.send(TuiEvent::Entry(TimelineEntry::System(report)));
                    }
                    Err(error) => {
                        let _ = tx.send(TuiEvent::Entry(TimelineEntry::Error(format!(
                            "Update failed: {error}"
                        ))));
                    }
                });
            }
            Ok(DashboardAction::RefreshConnect) => {
                let errors = crate::connect_actions::mcp_load_errors(&dir, &cwd);
                if !errors.is_empty() {
                    connect_notice(tx, false, errors.join("; "));
                }
                send_connect_snapshot(tx, &dir, &cwd, &config, conversation);
            }
            Ok(DashboardAction::ConnectAddMcpPreset {
                preset_id,
                scope,
                install,
                url,
            }) => {
                if install {
                    let worker = mcp_reconnect.clone();
                    let dir = dir.clone();
                    thread::spawn(move || {
                        match crate::connect_actions::install_and_add_preset(
                            &dir,
                            &worker.cwd,
                            &preset_id,
                            scope,
                            url.as_deref(),
                        ) {
                            Ok(message) => {
                                connect_notice(&worker.tx, true, message);
                                worker.run(McpReconnect::next_generation(), false);
                            }
                            Err(error) => {
                                connect_notice(
                                    &worker.tx,
                                    false,
                                    crate::connect_actions::safe_text(&error.to_string()),
                                );
                                let _ = worker.actions.send(DashboardAction::RefreshConnect);
                            }
                        }
                    });
                } else {
                    match crate::connect_actions::add_preset(
                        &dir,
                        &cwd,
                        &preset_id,
                        scope,
                        url.as_deref(),
                    ) {
                        Ok(message) => {
                            connect_notice(tx, true, message);
                            mcp_reconnect.spawn(false);
                        }
                        Err(error) => connect_notice(
                            tx,
                            false,
                            crate::connect_actions::safe_text(&error.to_string()),
                        ),
                    }
                    send_connect_snapshot(tx, &dir, &cwd, &config, conversation);
                }
            }
            Ok(DashboardAction::ConnectAddMcpCustom {
                name,
                scope,
                target,
            }) => {
                match crate::connect_actions::add_custom(&dir, &cwd, &name, scope, &target) {
                    Ok(message) => {
                        connect_notice(tx, true, message);
                        mcp_reconnect.spawn(false);
                    }
                    Err(error) => connect_notice(
                        tx,
                        false,
                        crate::connect_actions::safe_text(&error.to_string()),
                    ),
                }
                send_connect_snapshot(tx, &dir, &cwd, &config, conversation);
            }
            Ok(DashboardAction::ConnectRemoveMcp { name, scope }) => {
                match crate::connect_actions::remove_mcp(&dir, &cwd, &name, scope) {
                    Ok(message) => {
                        connect_notice(tx, true, message);
                        mcp_reconnect.spawn(true);
                    }
                    Err(error) => connect_notice(
                        tx,
                        false,
                        crate::connect_actions::safe_text(&error.to_string()),
                    ),
                }
                send_connect_snapshot(tx, &dir, &cwd, &config, conversation);
            }
            Ok(DashboardAction::ConnectReconnectMcp) => mcp_reconnect.spawn(false),
            Ok(DashboardAction::TestAcpBridge) => {
                let tx = tx.clone();
                let config = config.clone();
                thread::spawn(move || {
                    let _ = tx.send(TuiEvent::ConnectAcpTestResult(acp_bridge_test(config)));
                });
            }
            Ok(DashboardAction::ConnectSetupApp { app, remove }) => {
                match crate::connect_actions::setup_app(app, remove) {
                    Ok(message) => connect_notice(tx, true, message),
                    Err(error) => connect_notice(
                        tx,
                        false,
                        crate::connect_actions::safe_text(&error.to_string()),
                    ),
                }
                send_connect_snapshot(tx, &dir, &cwd, &config, conversation);
            }
            Ok(
                action @ (DashboardAction::ConnectAddAcpAgent { .. }
                | DashboardAction::ConnectRemoveAcpAgent { .. }
                | DashboardAction::ConnectAddRemote(_)
                | DashboardAction::ConnectRemoveRemote { .. }
                | DashboardAction::ConnectSetRemoteMode { .. }),
            ) => {
                let mut change =
                    crate::connect_actions::change_config(&dir, &cwd, &config, &action);
                let mut restart_now = false;
                if let Some(mut updated) = change.updated.take() {
                    preserve_permission_policy(&mut updated, permission_policy);
                    last_config_fp = meh_config::config_files_fingerprint(&dir, Some(&cwd));
                    last_config_error = None;
                    // The refresh block re-syncs remotes into the tool engine.
                    refresh_conversation = true;
                    let rebuild = config_requires_restart(&config, &updated);
                    let _ = tx.send(TuiEvent::ConfigReloaded(updated.clone()));
                    config = updated;
                    if rebuild {
                        let busy = active_turn.as_ref().is_some_and(|(_, emitted)| {
                            !emitted.load(std::sync::atomic::Ordering::Acquire)
                        });
                        if busy {
                            pending_restart = Some(config.clone());
                            change.message.push_str(
                                " Providers reload after the current turn (background shells are reset).",
                            );
                        } else {
                            restart_now = true;
                            change
                                .message
                                .push_str(" Reloading providers (background shells are reset).");
                        }
                    } else if let Some(pending) = pending_restart.as_mut() {
                        *pending = config.clone();
                    }
                }
                connect_notice(tx, change.ok, change.message);
                send_connect_snapshot(tx, &dir, &cwd, &config, conversation);
                if restart_now {
                    return Ok(Some(config));
                }
            }
            Ok(DashboardAction::TestRemote { id }) => {
                let remote = config.remotes.iter().find(|r| r.id == id).cloned();
                let tx = tx.clone();
                thread::spawn(move || {
                    let result = match remote {
                        Some(remote) => crate::connect_actions::remote_test_result(
                            &meh_orchestrator::test_remote_connection(&remote),
                        ),
                        None => meh_tui::ConnectTestResult {
                            ok: false,
                            message: format!("remote '{id}' not found"),
                            elapsed_ms: None,
                        },
                    };
                    let _ = tx.send(TuiEvent::ConnectRemoteTestResult { id, result });
                });
            }
            Ok(DashboardAction::ShowConnect { section }) => {
                let snapshot = connect_snapshot(&dir, &cwd, &config, conversation);
                let _ = tx.send(TuiEvent::Entry(TimelineEntry::System(
                    crate::connect_actions::summary_text(&snapshot, section),
                )));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(None)
}

fn load_and_validate_config(cwd: &Path) -> Result<(AppConfig, Vec<String>), String> {
    let loaded = AppConfig::load_merged(Some(cwd)).map_err(|e| e.to_string())?;
    let issues = loaded.validate();
    let errors: Vec<String> = issues
        .iter()
        .filter(|i| i.is_error())
        .map(|i| i.message.clone())
        .collect();
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    let warnings = issues
        .into_iter()
        .filter(|i| !i.is_error())
        .map(|i| i.message)
        .collect();
    Ok((loaded, warnings))
}

fn record_external_ticket_in_store(
    config: &AppConfig,
    db: &SqliteHistoryStore,
    provider_id: &str,
    label: &str,
    note: &str,
    now_unix: i64,
) -> meh_core::Result<ResetEvent> {
    let provider = config
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
        .ok_or_else(|| MehError::Config("provider is not configured".into()))?;
    meh_providers::usage_service::record_external_ticket(&Sink(db), provider, label, note, now_unix)
}

pub fn record_external_ticket(
    config: &AppConfig,
    provider_id: &str,
    label: &str,
    note: &str,
) -> anyhow::Result<()> {
    let db = store(&meh_config::global_meh_dir().join("history.db"))?;
    record_external_ticket_in_store(config, &db, provider_id, label, note, now())?;
    Ok(())
}

/// How long `meh --acp` waits for providers to list their models before falling back to
/// the built-in catalog for the slow ones.
const ACP_MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);

struct AcpSession {
    cwd: std::path::PathBuf,
    additional_roots: Vec<std::path::PathBuf>,
    client_servers: std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    approval: Arc<acp_approval::SessionPermissionHandler>,
    provider: ProviderConfig,
    model: String,
    effort: meh_core::ReasoningEffort,
    /// Built on the first prompt for `provider` and dropped when the selection moves to
    /// another provider, so clients can browse models without starting anything.
    adapter: Option<Adapter>,
    conversation: ConversationRunner,
    /// Whether `conversation` hands MCP servers to a nested ACP agent instead of running them.
    nested: bool,
}

impl AcpSession {
    fn ensure_adapter(&mut self, config: &AppConfig) -> anyhow::Result<&Adapter> {
        if self.adapter.is_none() {
            let nested = self.provider.kind == ProviderKind::AcpAgent;
            let servers = if nested || nested != self.nested {
                Some(merged_mcp_servers(&self.cwd, self.client_servers.clone())?)
            } else {
                None
            };
            if nested != self.nested {
                let history = std::mem::take(&mut self.conversation.history);
                self.conversation = ConversationRunner::new_with_resolved_mcp(
                    config,
                    &self.cwd,
                    &self.additional_roots,
                    if nested { None } else { servers.clone() },
                )?;
                self.conversation.history = history;
                self.nested = nested;
            }
            let adapter = Adapter::new_with_permissions_at(
                self.provider.clone(),
                self.approval.clone(),
                &self.cwd,
                servers.filter(|_| nested).map(to_acp_mcp_servers),
                &self.additional_roots,
            )?;
            adapter.adapter().set_effort(self.effort);
            self.adapter = Some(adapter);
        }
        Ok(self.adapter.as_ref().expect("adapter was just built"))
    }
}

struct ProtocolHost {
    config: AppConfig,
    sessions: std::sync::Mutex<HashMap<String, Arc<std::sync::Mutex<AcpSession>>>>,
    cached_models: std::sync::Mutex<Option<Vec<acp_host::ModelEntry>>>,
    mcp_policy: mcp_actions::Policy,
}
impl ProtocolHost {
    fn new(config: AppConfig) -> Self {
        Self::with_mcp_policy(config, mcp_actions::Policy::default())
    }
    fn with_mcp_policy(config: AppConfig, policy: mcp_actions::Policy) -> Self {
        Self {
            config,
            sessions: Default::default(),
            cached_models: Default::default(),
            mcp_policy: policy,
        }
    }

    fn session(&self, id: &str) -> anyhow::Result<Arc<std::sync::Mutex<AcpSession>>> {
        self.sessions
            .lock()
            .map_err(|_| anyhow::anyhow!("session lock unavailable"))?
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown session"))
    }

    fn resolve_initial_model(&self) -> anyhow::Result<(meh_core::ProviderConfig, String)> {
        if let Some(active) = self.config.active_model_ref() {
            if let Some(cfg) = self
                .config
                .providers
                .iter()
                .find(|p| p.id == active.provider_id && p.enabled)
            {
                return Ok((cfg.clone(), active.model_id));
            }
        }
        let cfg = self
            .config
            .general
            .default_provider
            .as_deref()
            .and_then(|id| {
                self.config
                    .providers
                    .iter()
                    .find(|p| p.id == id && p.enabled)
            })
            .or_else(|| self.config.providers.iter().find(|p| p.enabled))
            .ok_or_else(|| anyhow::anyhow!("no enabled provider configured"))?;
        let model = cfg
            .default_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                meh_core::default_models_for_kind(cfg.kind)
                    .into_iter()
                    .next()
                    .map(|m| m.id)
            })
            .ok_or_else(|| anyhow::anyhow!("no model configured for provider '{}'", cfg.id))?;
        Ok((cfg.clone(), model))
    }

    /// Models of every enabled provider, listed in parallel. A provider that does not answer
    /// within [`ACP_MODEL_DISCOVERY_TIMEOUT`] (or fails) contributes its built-in catalog.
    fn discover_models(&self) -> Vec<acp_host::ModelEntry> {
        if let Ok(guard) = self.cached_models.lock() {
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let providers: Vec<ProviderConfig> = self
            .config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .cloned()
            .collect();
        let (tx, rx) = mpsc::channel();
        for (index, provider) in providers.iter().cloned().enumerate() {
            let tx = tx.clone();
            // Detached: a hung endpoint must not hold up session creation.
            thread::spawn(move || {
                let listed = Adapter::new(provider)
                    .ok()
                    .and_then(|adapter| adapter.adapter().list_models().ok())
                    .filter(|list| !list.is_empty());
                let _ = tx.send((index, listed));
            });
        }
        drop(tx);
        let mut listed: Vec<Option<Vec<meh_core::ModelInfo>>> = vec![None; providers.len()];
        let deadline = std::time::Instant::now() + ACP_MODEL_DISCOVERY_TIMEOUT;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok((index, models)) => listed[index] = models,
                Err(_) => break,
            }
        }
        let mut entries = Vec::new();
        for (provider, listed) in providers.iter().zip(listed) {
            let mut models: Vec<meh_core::ModelInfo> = match listed {
                Some(list) => list.into_iter().map(meh_core::enrich_model_info).collect(),
                None => meh_core::default_models_for_kind(provider.kind),
            };
            if let Some(default_id) = provider
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
            {
                if !models.iter().any(|m| m.id == default_id) {
                    models.insert(0, meh_core::model_info(default_id));
                }
            }
            entries.extend(models.into_iter().map(|info| acp_host::ModelEntry {
                provider_id: provider.id.clone(),
                info,
            }));
        }
        if let Ok(mut guard) = self.cached_models.lock() {
            *guard = Some(entries.clone());
        }
        entries
    }

    fn build_config_options(
        &self,
        current_provider_id: &str,
        current_model_id: &str,
        current_effort: meh_core::ReasoningEffort,
    ) -> Vec<agent_client_protocol::v1::schema::SessionConfigOption> {
        use agent_client_protocol::v1::schema::{
            SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
        };
        let mut entries = self.discover_models();
        let providers: Vec<(String, String, Option<String>)> = self
            .config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| {
                (
                    p.id.clone(),
                    p.display_name.clone(),
                    p.default_model.clone(),
                )
            })
            .collect();
        let listed = entries
            .iter()
            .any(|e| e.provider_id == current_provider_id && e.info.id == current_model_id);
        if !listed && providers.iter().any(|(id, ..)| id == current_provider_id) {
            entries.push(acp_host::ModelEntry {
                provider_id: current_provider_id.to_string(),
                info: meh_core::model_info(current_model_id),
            });
        }
        let groups =
            acp_host::model_groups(&entries, &providers, current_provider_id, current_model_id);
        if groups.is_empty() {
            return Vec::new();
        }
        let effort_options: Vec<SessionConfigSelectOption> = meh_core::ReasoningEffort::ALL
            .iter()
            .map(|e| {
                SessionConfigSelectOption::new(e.canonical_name(), e.display_name())
                    .description(e.description())
            })
            .collect();
        vec![
            SessionConfigOption::select(
                "model",
                "Model",
                meh_core::format_model_ref(current_provider_id, current_model_id),
                groups,
            )
            .category(SessionConfigOptionCategory::Model)
            .description("Provider and model routed by Meow Harness"),
            SessionConfigOption::select(
                "effort",
                "Effort",
                current_effort.canonical_name(),
                effort_options,
            )
            .category(SessionConfigOptionCategory::ThoughtLevel)
            .description("Reasoning / thinking effort level"),
        ]
    }
}
impl meh_protocol::acp::Backend for ProtocolHost {
    fn new_session(
        &self,
        request: agent_client_protocol::v1::schema::NewSessionRequest,
    ) -> anyhow::Result<String> {
        if !request.cwd.is_absolute() {
            anyhow::bail!("session working directory must be absolute");
        }
        if request.system_prompt.is_some() {
            anyhow::bail!("client-supplied system prompts are not supported");
        }
        let mut client_servers = std::collections::BTreeMap::new();
        for server in request.mcp_servers {
            match server {
                agent_client_protocol::v1::schema::McpServer::Stdio(server) => {
                    if server.name.trim().is_empty() || !server.command.is_absolute() {
                        anyhow::bail!("MCP server requires a name and an absolute command path");
                    }
                    let command = server
                        .command
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("MCP command path is not valid UTF-8"))?
                        .to_owned();
                    let mut env = std::collections::BTreeMap::new();
                    for var in server.env {
                        if env.insert(var.name, var.value).is_some() {
                            anyhow::bail!("duplicate MCP environment variable");
                        }
                    }
                    let config = meh_protocol::mcp::ServerConfig::Stdio {
                        command,
                        args: server.args,
                        env,
                    };
                    if client_servers.insert(server.name, config).is_some() {
                        anyhow::bail!("duplicate client MCP server name");
                    }
                }
                agent_client_protocol::v1::schema::McpServer::Http(server) => {
                    if server.name.trim().is_empty() {
                        anyhow::bail!("MCP server requires a name");
                    }
                    let config = meh_protocol::mcp::ServerConfig::http_with_headers(
                        server.url,
                        server
                            .headers
                            .into_iter()
                            .map(|header| (header.name, header.value)),
                    )?;
                    if client_servers.insert(server.name, config).is_some() {
                        anyhow::bail!("duplicate client MCP server name");
                    }
                }
                _ => anyhow::bail!("this MCP transport is not supported by the ACP server"),
            }
        }
        let cwd = request.cwd.canonicalize()?;
        if !cwd.is_dir() {
            anyhow::bail!("session working directory must be a directory");
        }
        let mut additional_roots = Vec::new();
        for root in request.additional_directories {
            if !root.is_absolute() {
                anyhow::bail!("additional workspace root must be absolute");
            }
            let root = root.canonicalize()?;
            if !root.is_dir() {
                anyhow::bail!("additional workspace root must be a directory");
            }
            if root != cwd && !additional_roots.contains(&root) {
                additional_roots.push(root);
            }
        }
        let (provider, model) = self.resolve_initial_model()?;
        let config = self.config.clone();
        // MCP clients start their own runtimes, so they cannot be created on a thread that
        // already belongs to the ACP runtime.
        let session = std::thread::spawn(move || -> anyhow::Result<AcpSession> {
            let approval = Arc::new(acp_approval::SessionPermissionHandler::new(
                config.effective_permissions().acp_decision() == meh_core::PermissionDecision::Deny,
            ));
            let nested = provider.kind == ProviderKind::AcpAgent;
            let servers = merged_mcp_servers(&cwd, client_servers.clone())?;
            let conversation = ConversationRunner::new_with_resolved_mcp(
                &config,
                &cwd,
                &additional_roots,
                if nested { None } else { Some(servers) },
            )?;
            Ok(AcpSession {
                cwd,
                additional_roots,
                client_servers,
                approval,
                effort: conversation.effort,
                provider,
                model,
                adapter: None,
                conversation,
                nested,
            })
        })
        .join()
        .map_err(|_| anyhow::anyhow!("session worker failed"))??;
        let id = uuid::Uuid::new_v4().to_string();
        self.sessions
            .lock()
            .map_err(|_| anyhow::anyhow!("session lock unavailable"))?
            .insert(id.clone(), Arc::new(std::sync::Mutex::new(session)));
        Ok(id)
    }
    fn session_config_options(
        &self,
        session_id: &str,
    ) -> Vec<agent_client_protocol::v1::schema::SessionConfigOption> {
        let Ok(session) = self.session(session_id) else {
            return Vec::new();
        };
        let (provider_id, model, effort) = match session.lock() {
            Ok(guard) => (guard.provider.id.clone(), guard.model.clone(), guard.effort),
            Err(_) => return Vec::new(),
        };
        self.build_config_options(&provider_id, &model, effort)
    }
    fn set_session_config_option(
        &self,
        request: agent_client_protocol::v1::schema::SetSessionConfigOptionRequest,
    ) -> anyhow::Result<Vec<agent_client_protocol::v1::schema::SessionConfigOption>> {
        let config_id = request.config_id.to_string();
        if config_id != "model" && config_id != "effort" {
            anyhow::bail!("unsupported session config option '{config_id}'");
        }
        let raw_value = request
            .value
            .as_value_id()
            .ok_or_else(|| anyhow::anyhow!("config option '{config_id}' expects a string value"))?
            .to_string();
        let session = self.session(&request.session_id.to_string())?;
        let mut guard = session
            .lock()
            .map_err(|_| anyhow::anyhow!("session is unavailable"))?;
        if config_id == "effort" {
            let effort = meh_core::ReasoningEffort::parse(&raw_value)
                .ok_or_else(|| anyhow::anyhow!("invalid effort level '{raw_value}'"))?;
            guard.effort = effort;
            if let Some(adapter) = &guard.adapter {
                adapter.adapter().set_effort(effort);
            }
        } else {
            let enabled_ids: Vec<&str> = self
                .config
                .providers
                .iter()
                .filter(|p| p.enabled)
                .map(|p| p.id.as_str())
                .collect();
            let resolved =
                meh_core::ModelRef::resolve(&raw_value, &enabled_ids, Some(&guard.provider.id))
                    .ok_or_else(|| anyhow::anyhow!("invalid model selection '{raw_value}'"))?;
            let target = self
                .config
                .providers
                .iter()
                .find(|p| p.id == resolved.provider_id && p.enabled)
                .cloned()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "provider '{}' is unavailable or disabled",
                        resolved.provider_id
                    )
                })?;
            // Switching is just a selection; the adapter is rebuilt on the next prompt and the
            // conversation history carries over.
            if guard.provider.id != target.id {
                guard.provider = target;
                guard.adapter = None;
            }
            guard.model = resolved.model_id;
        }
        let (provider_id, model, effort) =
            (guard.provider.id.clone(), guard.model.clone(), guard.effort);
        drop(guard);
        Ok(self.build_config_options(&provider_id, &model, effort))
    }
    fn prompt(
        &self,
        request: agent_client_protocol::v1::schema::PromptRequest,
        turn: meh_protocol::acp::PromptTurn,
    ) -> anyhow::Result<agent_client_protocol::v1::schema::StopReason> {
        use agent_client_protocol::v1::schema::StopReason;
        let session = self.session(&request.session_id.to_string())?;
        let text = acp_host::prompt_text(request.prompt)?;
        let config = self.config.clone();
        std::thread::spawn(move || -> anyhow::Result<StopReason> {
            let mut guard = session
                .lock()
                .map_err(|_| anyhow::anyhow!("session is unavailable"))?;
            guard.ensure_adapter(&config)?;
            let cancel = turn.cancel_flag();
            // An approval raised while a tool runs is attached to that tool's card.
            let current_tool: Arc<std::sync::Mutex<Option<String>>> = Default::default();
            let approve: meh_protocol::acp::ApprovalHandler = {
                let turn = turn.clone();
                let current_tool = current_tool.clone();
                Arc::new(move |title: String, arguments: String| {
                    let id = current_tool
                        .lock()
                        .ok()
                        .and_then(|current| current.clone())
                        .unwrap_or_else(|| format!("meh-approval-{}", uuid::Uuid::new_v4()));
                    turn.request_permission(acp_host::permission_request(&id, &title, &arguments))
                })
            };
            let session = &mut *guard;
            let _approval_guard = session.approval.enter(approve.clone())?;
            // The conversation raises approvals as TUI events; answer them through ACP.
            let (events, rx) = mpsc::channel();
            let bridge = thread::spawn(move || {
                while let Ok(event) = rx.recv() {
                    if let TuiEvent::ToolApproval {
                        name,
                        arguments,
                        reply,
                    } = event
                    {
                        let _ = reply.send(approve(
                            acp_host::approval_title(&name, &arguments),
                            arguments,
                        ));
                    }
                }
            });
            let AcpSession {
                cwd,
                adapter,
                model,
                effort,
                conversation,
                ..
            } = session;
            conversation.effort = *effort;
            let adapter = adapter.as_ref().expect("adapter ensured above");
            let mut open_tools: Vec<String> = Vec::new();
            let result = {
                let mut observer = |event: TurnEvent<'_>| match event {
                    TurnEvent::Text(text) => turn.message_chunk(text),
                    TurnEvent::Reasoning(text) => turn.thought_chunk(text),
                    TurnEvent::ToolStarted {
                        id,
                        name,
                        arguments,
                    } => {
                        if let Ok(mut current) = current_tool.lock() {
                            *current = Some(id.to_string());
                        }
                        open_tools.push(id.to_string());
                        turn.send(acp_host::tool_started(id, name, arguments, cwd));
                    }
                    TurnEvent::ToolFinished {
                        id,
                        output,
                        is_error,
                    } => {
                        if let Ok(mut current) = current_tool.lock() {
                            *current = None;
                        }
                        open_tools.retain(|open| open != id);
                        turn.send(acp_host::tool_finished(id, output, is_error));
                    }
                };
                conversation.complete_observed(
                    adapter.adapter(),
                    model,
                    &text,
                    Some(&events),
                    Some(&cancel),
                    &mut observer,
                )
            };
            drop(events);
            bridge
                .join()
                .map_err(|_| anyhow::anyhow!("approval worker failed"))?;
            let cancelled = turn.is_cancelled() || matches!(result, Err(MehError::Interrupted));
            for id in open_tools {
                turn.send(acp_host::tool_closed(&id, cancelled));
            }
            match result {
                Ok(_) => Ok(StopReason::EndTurn),
                Err(_) if cancelled => Ok(StopReason::Cancelled),
                Err(error) => Err(error.into()),
            }
        })
        .join()
        .map_err(|_| anyhow::anyhow!("provider worker failed"))?
    }
}
impl meh_protocol::mcp::Backend for ProtocolHost {
    fn invoke(&self, name: &str, args: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        if matches!(name, "meh_spawn_subagent" | "meh_session_send") {
            return mcp_actions::invoke(
                self.mcp_policy,
                &mcp_actions::HostActions {
                    config: self.config.clone(),
                },
                name,
                args,
            );
        }
        let db = store(&meh_config::global_meh_dir().join("history.db"))?;
        match name {
            "meh_providers_status" => Ok(serde_json::to_value(db.list_provider_statuses()?)?),
            "meh_usage_summary" => Ok(serde_json::to_value(db.history_summary()?)?),
            "meh_goal_status" => Ok(serde_json::to_value(db.list_goals()?)?),
            _ => anyhow::bail!("operation unavailable: host authorization is not configured"),
        }
    }
}
pub fn acp_self_test_in_process(
    config: AppConfig,
) -> anyhow::Result<meh_protocol::acp::AcpHandshakeReport> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(meh_protocol::acp::self_test_in_process(Arc::new(
            ProtocolHost::new(config),
        )))
}
pub fn serve_acp(config: AppConfig) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(meh_protocol::acp::serve_stdio(Arc::new(ProtocolHost::new(
        config,
    ))))?;
    Ok(())
}
pub fn serve_mcp(
    config: AppConfig,
    allow_spawn: bool,
    allow_session_send: bool,
) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(meh_protocol::mcp::serve_stdio(Arc::new(
        ProtocolHost::with_mcp_policy(
            config,
            mcp_actions::Policy {
                allow_spawn,
                allow_session_send,
            },
        ),
    )))?;
    Ok(())
}

/// Serve the same policy-controlled MCP backend via loopback HTTP.
pub fn serve_mcp_http(
    config: AppConfig,
    allow_spawn: bool,
    allow_session_send: bool,
    address: std::net::SocketAddr,
) -> anyhow::Result<()> {
    if !address.ip().is_loopback() {
        anyhow::bail!("MCP HTTP listener must bind a loopback address");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(address).await?;
        eprintln!(
            "MCP HTTP listening at http://{}/mcp",
            listener.local_addr()?
        );
        let backend = Arc::new(ProtocolHost::with_mcp_policy(
            config,
            mcp_actions::Policy {
                allow_spawn,
                allow_session_send,
            },
        ));
        meh_protocol::mcp::serve_http(listener, backend).await
    })
}

/// Run a goal in the caller's thread; the TUI starts this in a worker.
pub fn run_goal(
    config: AppConfig,
    objective: String,
    verification: String,
    events: Option<Sender<TuiEvent>>,
) -> anyhow::Result<()> {
    if objective.trim().is_empty() || verification.trim().is_empty() {
        anyhow::bail!("Goal objective and verification command are required");
    }
    let mut goal = meh_core::GoalState::new(objective.clone(), now());
    goal.items.push(meh_core::GoalItem {
        title: objective,
        done: false,
    });
    goal.verification_cmd = Some(verification);
    run_goal_inner(config, GoalRun::New(goal), events)
}

pub fn resume_goal(
    config: AppConfig,
    id: uuid::Uuid,
    events: Option<Sender<TuiEvent>>,
) -> anyhow::Result<()> {
    run_goal_inner(config, GoalRun::Resume(id), events)
}

enum GoalRun {
    New(meh_core::GoalState),
    Resume(uuid::Uuid),
}

fn run_goal_inner(
    config: AppConfig,
    selection: GoalRun,
    events: Option<Sender<TuiEvent>>,
) -> anyhow::Result<()> {
    use meh_core::GoalPhase;
    use meh_orchestrator::{goal_driver::GoalDriver, goal_store::GoalStore};
    let cwd = std::env::current_dir()?;
    let adapters: Vec<_> = config
        .providers
        .iter()
        .filter(|p| p.enabled && p.default_model.is_some())
        .filter_map(|p| {
            let permissions: Arc<dyn meh_providers::acp::PermissionHandler> = match events.as_ref()
            {
                Some(tx) => Arc::new(acp_approval::TuiPermissionHandler::new(
                    tx.clone(),
                    Arc::new(std::sync::atomic::AtomicU8::new(
                        acp_approval::encode_decision(
                            config.effective_permissions().acp_decision(),
                        ),
                    )),
                )),
                None => Arc::new(meh_providers::acp::DenyPermissions),
            };
            Adapter::new_with_permissions(p.clone(), permissions).ok()
        })
        .collect();
    if adapters.is_empty() {
        anyhow::bail!("No enabled provider with a default model is available");
    }
    let provider_id = config
        .general
        .default_provider
        .as_ref()
        .filter(|id| adapters.iter().any(|a| a.adapter().id() == id.as_str()))
        .cloned()
        .unwrap_or_else(|| adapters[0].adapter().id().into());
    let ids: Vec<String> = adapters
        .iter()
        .map(|a| a.adapter().id().to_owned())
        .collect();
    let db = store(&meh_config::global_meh_dir().join("history.db"))?;
    let goal_store = GoalStore::new(
        store(&meh_config::global_meh_dir().join("history.db"))?,
        &cwd,
    );
    let sink = Sink(&db);
    let providers = adapters
        .iter()
        .map(|a| Provider {
            adapter: a.adapter(),
            tracker: a.tracker(),
        })
        .collect();
    let mut service = UsageService::new(providers, &sink);
    let (notify, recoveries) = mpsc::channel();
    service.subscribe(notify);
    let (mut goal, session_id, resumed, _goal_lock) = match selection {
        GoalRun::New(goal) => {
            let guard = goal_store.lock(goal.id)?;
            (goal, uuid::Uuid::new_v4().to_string(), false, guard)
        }
        GoalRun::Resume(id) => {
            let guard = goal_store.lock(id)?;
            let goal = goal_store
                .get_for_project(id)?
                .ok_or_else(|| anyhow::anyhow!("Goal {id} was not found in this project"))?;
            let session_id = goal_store
                .session_id(id)?
                .ok_or_else(|| anyhow::anyhow!("Goal session is missing"))?;
            (goal, session_id, true, guard)
        }
    };
    if goal.objective.trim().is_empty()
        || goal
            .verification_cmd
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
    {
        anyhow::bail!("Saved goal has no objective or verification command");
    }
    if goal.phase == GoalPhase::Completed {
        anyhow::bail!("Goal is already completed");
    }
    if matches!(
        goal.phase,
        GoalPhase::Executing | GoalPhase::RateLimitPaused
    ) && goal
        .active_provider_id
        .as_ref()
        .is_none_or(|id| !ids.contains(id))
    {
        anyhow::bail!(
            "The saved goal's active provider is unavailable; configure it before resuming"
        );
    }
    if goal.phase == GoalPhase::Failed {
        goal.phase = GoalPhase::Verifying;
        goal.updated_at_unix = now();
    }
    let verification = goal
        .verification_cmd
        .clone()
        .expect("validated verification");
    let mut driver = GoalDriver::new(
        goal,
        &goal_store,
        session_id,
        ids,
        config.orchestration.auto_failover_on_rate_limit,
        config.orchestration.auto_resume_on_reset,
    )?;
    if driver.goal.phase == GoalPhase::Planning {
        driver.start(&provider_id, now())?;
    }
    let mut conversation = ConversationRunner::new(&config, &cwd)?;
    let emit = |message: String| {
        if let Some(tx) = &events {
            report(tx, message);
        } else {
            println!("{message}");
        }
    };
    emit(format!(
        "Goal {} {}; verification: {}",
        driver.goal.id,
        if resumed { "resumed" } else { "started" },
        verification
    ));
    let mut failures = 0usize;
    let mut retry_at: HashMap<String, i64> = HashMap::new();
    if driver.goal.phase == GoalPhase::RateLimitPaused {
        let id = driver
            .goal
            .active_provider_id
            .as_ref()
            .expect("validated provider")
            .clone();
        // The precise previous limit deadline is not stored. Require a fresh
        // successful inference probe before treating the provider as recovered.
        service.observe_rate_limit(&id, None, now());
        retry_at.insert(id, now());
    }
    loop {
        if events
            .as_ref()
            .is_some_and(|tx| tx.send(TuiEvent::GoalHeartbeat).is_err())
        {
            anyhow::bail!("TUI disconnected");
        }
        let readings = service.poll(now())?;
        let statuses: Vec<_> = readings
            .into_iter()
            .map(|r| (r.provider_id, r.status))
            .collect();
        for alert in recoveries.try_iter() {
            if driver.recovery(&alert, now())? {
                emit(format!(
                    "Goal resumed after {} recovered",
                    alert.provider_id
                ));
            }
        }
        match driver.goal.phase {
            GoalPhase::Executing => {
                let mut observed_limit = None;
                let step = driver.step(&statuses, now(), |id, item| {
                    let adapter = adapters.iter().find(|a| a.adapter().id() == id).ok_or_else(|| MehError::Config("goal provider unavailable".into()))?;
                    let model = adapter.adapter().config().default_model.as_deref().ok_or_else(|| MehError::Config("goal provider has no model".into()))?;
                    let prompt = format!("Complete this goal: {item}\nVerification command: {verification}\nMake the changes needed for verification to pass. Previous failed verification attempts: {failures}.");
                    let response = match conversation.complete(adapter.adapter(), model, &prompt, events.as_ref()) {
                        Err(error @ MehError::RateLimited { .. }) => {
                            if let MehError::RateLimited { retry_after_secs, .. } = &error { observed_limit = Some((id.to_owned(), *retry_after_secs)); }
                            return Err(error);
                        }
                        other => other?,
                    };
                    if events.is_none() { emit(response.text); }
                    let output = conversation.engine.shell(&verification, true)?;
                    if !output.status.success() { return Err(MehError::Config("goal verification command failed".into())); }
                    Ok(())
                });
                if let Some((id, retry)) = observed_limit {
                    service.observe_rate_limit(&id, retry, now());
                    let delay = retry
                        .unwrap_or(config.general.live_recovery_polling_secs.max(1))
                        .max(1);
                    retry_at.insert(
                        id,
                        now().saturating_add(i64::try_from(delay).unwrap_or(i64::MAX)),
                    );
                }
                match step {
                    Ok(()) => failures = 0,
                    Err(MehError::Config(message))
                        if message == "goal verification command failed" =>
                    {
                        failures += 1;
                        emit(format!(
                            "Verification failed; goal remains incomplete (attempt {failures}/10)."
                        ));
                        if failures >= 10 {
                            anyhow::bail!(
                                "Verification failed after 10 attempts; goal remains incomplete"
                            );
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            GoalPhase::RateLimitPaused => {
                if !config.orchestration.auto_resume_on_reset {
                    anyhow::bail!("Goal paused for rate limits; automatic resume is disabled");
                }
                emit("Goal paused for rate limits; waiting for recovery.".into());
                thread::sleep(Duration::from_secs(
                    config.general.live_recovery_polling_secs.max(1),
                ));
                let due: Vec<_> = retry_at
                    .iter()
                    .filter(|(_, deadline)| now() >= **deadline)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in due {
                    let Some(adapter) =
                        adapters.iter().find(|adapter| adapter.adapter().id() == id)
                    else {
                        continue;
                    };
                    // A CLI/ACP agent may execute tools even for a short prompt; never probe it automatically.
                    if !matches!(
                        adapter.adapter().kind(),
                        ProviderKind::OpenAiCompat
                            | ProviderKind::AnthropicCompat
                            | ProviderKind::Grok
                            | ProviderKind::Gemini
                            | ProviderKind::ChatGptOAuth
                    ) {
                        retry_at.remove(&id);
                        emit(format!("Automatic inference probe is unavailable for {id}; waiting for a verified recovery notification."));
                        continue;
                    }
                    let Some(model) = adapter.adapter().config().default_model.as_ref() else {
                        continue;
                    };
                    let result = adapter
                        .adapter()
                        .complete(meh_providers::CompletionRequest {
                            model: model.clone(),
                            system_prompt: None,
                            prompt: "Reply OK.".into(),
                        });
                    match result {
                        Ok(_) => match service.confirm_inference_recovery(&id, now()) {
                            Ok(()) => {
                                retry_at.remove(&id);
                            }
                            Err(error) => {
                                emit(format!(
                                    "Could not record recovery for {id}: {error}; retrying."
                                ));
                                retry_at.insert(
                                    id,
                                    now().saturating_add(
                                        i64::try_from(
                                            config.general.live_recovery_polling_secs.max(1),
                                        )
                                        .unwrap_or(i64::MAX),
                                    ),
                                );
                            }
                        },
                        Err(MehError::RateLimited {
                            retry_after_secs, ..
                        }) => {
                            service.observe_rate_limit(&id, retry_after_secs, now());
                            let delay = retry_after_secs
                                .unwrap_or(config.general.live_recovery_polling_secs.max(1))
                                .max(1);
                            retry_at.insert(
                                id,
                                now().saturating_add(i64::try_from(delay).unwrap_or(i64::MAX)),
                            );
                        }
                        Err(error) => {
                            emit(format!("Recovery probe for {id} failed: {error}"));
                            retry_at.insert(
                                id,
                                now().saturating_add(
                                    i64::try_from(config.general.live_recovery_polling_secs.max(1))
                                        .unwrap_or(i64::MAX),
                                ),
                            );
                        }
                    }
                }
            }
            GoalPhase::Verifying => {
                let passed = driver.verify(&conversation.engine, true, now())?;
                if !passed {
                    anyhow::bail!("Goal verification failed");
                }
            }
            GoalPhase::Completed => {
                emit(format!(
                    "Goal {} completed; verification passed.",
                    driver.goal.id
                ));
                return Ok(());
            }
            GoalPhase::Failed => anyhow::bail!("Goal failed verification"),
            GoalPhase::Planning => anyhow::bail!("Goal is still planning"),
        }
    }
}

pub fn run_agent(
    config: &AppConfig,
    cwd: &Path,
    target: &str,
    prompt: String,
    role: String,
    worktree: bool,
) -> anyhow::Result<()> {
    let (provider, model) = target
        .split_once(':')
        .map_or((target, None), |(p, m)| (p, Some(m.to_owned())));
    let cfg = config
        .providers
        .iter()
        .find(|p| p.enabled && p.id == provider)
        .ok_or_else(|| anyhow::anyhow!("unknown or disabled provider: {provider}"))?
        .clone();
    let model = model
        .or(cfg.default_model.clone())
        .ok_or_else(|| anyhow::anyhow!("model is required"))?;
    let mut supervisor = meh_orchestrator::supervisor::SubagentSupervisor::with_workspace(cwd)?;
    supervisor.register(Adapter::new(cfg)?.into_provider());
    let response = supervisor.run(&meh_orchestrator::SubagentRequest {
        provider_id: provider.into(),
        model_id: Some(model.clone()),
        prompt,
        role,
        isolated_worktree: worktree,
    })?;
    record_subagent_usage(
        &meh_config::global_meh_dir().join("history.db"),
        uuid::Uuid::new_v4(),
        provider,
        &model,
        response.usage,
    )?;
    println!("{}", response.text);
    Ok(())
}

#[cfg(test)]
mod shell_escape_tests {
    use super::*;
    use meh_core::{PermissionDecision, PermissionMode, PermissionPolicy, ToolPermissionOverride};

    #[test]
    fn shell_escape_follows_the_shell_tool_policy_and_fails_closed() {
        let ask = PermissionPolicy::from_mode(PermissionMode::Ask);
        let expected_ask = ask.decision_for_tool("shell").unwrap();
        assert_eq!(shell_escape_decision(&ask), expected_ask);
        // AutoApprove auto-approves edits only; shell escapes still ask.
        assert_eq!(
            shell_escape_decision(&PermissionPolicy::from_mode(PermissionMode::AutoApprove)),
            PermissionDecision::Ask
        );
        let mut denied = PermissionPolicy::from_mode(PermissionMode::FullAccess);
        assert_eq!(shell_escape_decision(&denied), PermissionDecision::Allow);
        denied
            .tool_overrides
            .insert("shell".into(), ToolPermissionOverride::Deny);
        assert_eq!(shell_escape_decision(&denied), PermissionDecision::Deny);
    }

    #[test]
    fn inline_shell_output_keeps_the_tail_on_char_boundaries() {
        assert_eq!(tail_output("short", 16), ("short".to_string(), false));
        let (tail, cut) = tail_output("ééééé", 3);
        assert!(cut);
        assert_eq!(tail, "é");
    }

    #[cfg(unix)]
    #[test]
    fn gated_shell_runs_inline_or_refuses_without_approval() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Arc::new(meh_orchestrator::shell_manager::ShellManager::new());
        let conversation = Arc::new(std::sync::Mutex::new(
            ConversationRunner::new_with_resolved_mcp(&AppConfig::default(), dir.path(), &[], None)
                .unwrap(),
        ));
        let (tx, rx) = mpsc::channel();
        let run = |decision| {
            spawn_gated_shell(
                ShellEscape {
                    command: "echo meh-inline".into(),
                    inline: true,
                    decision,
                },
                dir.path().to_path_buf(),
                shells.clone(),
                conversation.clone(),
                tx.clone(),
            )
        };
        let next_entry = || loop {
            match rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() {
                TuiEvent::Entry(entry) => break entry,
                TuiEvent::ToolApproval { reply, .. } => {
                    let _ = reply.send(false);
                }
                _ => {}
            }
        };
        run(PermissionDecision::Allow);
        match next_entry() {
            TimelineEntry::ToolCall { name, detail } => {
                assert_eq!(name, "shell");
                assert!(detail.starts_with("echo meh-inline · exit 0"), "{detail}");
                assert!(detail.contains("meh-inline"));
            }
            other => panic!("unexpected {other:?}"),
        }
        run(PermissionDecision::Deny);
        assert!(matches!(next_entry(), TimelineEntry::Error(text) if text.contains("denied")));
        // `Ask` answered "no" by the approval card never runs the command.
        run(PermissionDecision::Ask);
        assert!(
            matches!(next_entry(), TimelineEntry::System(text) if text.contains("not approved"))
        );
        assert!(shells.list().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_engine_receives_configured_remotes() {
        let cwd = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.remotes.push(meh_core::RemoteHostConfig::new(
            "test",
            "user",
            "example.com",
        ));
        let runner =
            ConversationRunner::new_with_resolved_mcp(&config, cwd.path(), &[], None).unwrap();
        assert_eq!(runner.engine.remotes(), config.remotes.as_slice());
    }

    #[test]
    fn config_restart_rules() {
        let old = AppConfig::default();
        let mut changed = old.clone();
        changed.general.auto_reload_config = !changed.general.auto_reload_config;
        changed.general.default_permission_mode = "full_access".into();
        changed.keybindings.newline = "ctrl+j".into();
        assert!(!config_requires_restart(&old, &changed));
        changed.general.live_recovery_polling_secs += 1;
        assert!(config_requires_restart(&old, &changed));
        changed = old.clone();
        changed.general.config_watch_interval_secs += 1;
        assert!(config_requires_restart(&old, &changed));
        let provider: meh_core::ProviderConfig =
            toml::from_str("id = 'test'\ndisplay_name = 'Test'\nkind = 'open_ai_compat'").unwrap();
        changed = old.clone();
        changed.providers.push(provider);
        assert!(config_requires_restart(&old, &changed));
        let with_provider = changed.clone();
        changed.providers[0].enabled = false;
        assert!(config_requires_restart(&with_provider, &changed));
        changed.providers[0].display_name = "Edited".into();
        assert!(config_requires_restart(&with_provider, &changed));
        changed.providers.clear();
        assert!(config_requires_restart(&with_provider, &changed));
    }

    #[test]
    fn reload_preserves_permission_mode() {
        let mut config = AppConfig::default();
        let mut policy =
            meh_core::PermissionPolicy::from_mode(meh_core::PermissionMode::FullAccess);
        policy.set_override_for_key("shell", meh_core::ToolPermissionOverride::Ask);
        preserve_permission_policy(&mut config, &policy);
        assert_eq!(config.general.default_permission_mode, "full_access");
        assert_eq!(config.effective_permissions(), policy);
    }

    #[test]
    fn subagent_usage_is_linked_to_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let db = store(&path).unwrap();
        let id = uuid::Uuid::new_v4();
        db.create_session(&meh_storage::SessionRecord {
            id: id.to_string(),
            started_at_unix: now(),
            ended_at_unix: None,
            cwd: "/".into(),
            default_provider: "p".into(),
            default_model: "m".into(),
            title: "test".into(),
        })
        .unwrap();
        let usage = meh_core::TokenUsage {
            input_tokens: 12,
            output_tokens: 4,
            ..Default::default()
        };
        record_subagent_usage(&path, id, "p", "m", usage).unwrap();
        let sessions = db.recent_sessions(10, 0).unwrap();
        assert_eq!(sessions[0].id, id.to_string());
        assert_eq!(sessions[0].tokens, usage);
    }

    #[test]
    fn oauth_worker_reports_url_and_completes_asynchronously() {
        let (event_tx, event_rx) = mpsc::channel();
        let (action_tx, action_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        start_oauth_worker(event_tx, action_tx, move |events| {
            events.send(TuiEvent::Entry(TimelineEntry::System("test URL".into())))?;
            release_rx.recv()?;
            Ok(())
        });
        assert!(
            matches!(event_rx.recv_timeout(Duration::from_secs(2)).unwrap(), TuiEvent::Entry(TimelineEntry::System(text)) if text == "test URL")
        );
        assert!(action_rx.try_recv().is_err());
        release_tx.send(()).unwrap();
        assert!(matches!(
            action_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            DashboardAction::OAuthFinished(Ok(()))
        ));
    }
    use agent_client_protocol::v1::schema::{
        ContentBlock, NewSessionRequest, PromptRequest, SessionUpdate, StopReason, TextContent,
        ToolCallStatus, ToolCallUpdate,
    };
    use meh_protocol::acp::Backend;

    /// Run one ACP turn without a connection; returns the stop reason and every update.
    fn acp_turn(
        host: &ProtocolHost,
        request: PromptRequest,
        decide: impl Fn(&ToolCallUpdate) -> bool + Send + 'static,
    ) -> (anyhow::Result<StopReason>, Vec<SessionUpdate>) {
        meh_protocol::acp::run_local_turn(decide, |turn| host.prompt(request, turn))
    }

    /// Answer text of a turn that must end normally without asking for permission.
    fn acp_answer(host: &ProtocolHost, request: PromptRequest) -> String {
        let (stop, updates) = acp_turn(host, request, |_| panic!("unexpected permission request"));
        assert_eq!(stop.unwrap(), StopReason::EndTurn);
        meh_protocol::acp::agent_text(&updates)
    }
    #[test]
    #[cfg(unix)]
    fn acp_routes_text_to_configured_provider_and_rejects_unknown_session() {
        let mut config = AppConfig::default();
        config.skills.load_global_agents_dir = false;
        config.skills.load_global_meh_dir = false;
        config.skills.load_compat_files = false;
        config.general.default_provider = Some("test".into());
        config.providers.push(ProviderConfig {
            id: "test".into(),
            display_name: "Test".into(),
            kind: ProviderKind::CustomCli,
            enabled: true,
            base_url: None,
            default_model: Some("model".into()),
            command: Some("printf".into()),
            args: vec!["%s".into(), "{{prompt}}".into()],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        let host = ProtocolHost::new(config);
        assert!(host
            .new_session(NewSessionRequest::new("relative/path"))
            .is_err());
        assert!(host
            .new_session(NewSessionRequest::new("/tmp").mcp_servers(vec![
                agent_client_protocol::v1::schema::McpServer::Stdio(
                    agent_client_protocol::v1::schema::McpServerStdio::new("test", "command")
                )
            ]))
            .is_err());
        let request = || vec![ContentBlock::Text(TextContent::new("hello"))];
        assert!(
            acp_turn(&host, PromptRequest::new("unknown", request()), |_| false)
                .0
                .is_err()
        );
        let id = host.new_session(NewSessionRequest::new("/tmp")).unwrap();
        assert_eq!(
            acp_answer(&host, PromptRequest::new(id, request())),
            "hello"
        );
    }
    #[test]
    fn acp_client_http_mcp_is_connected_for_session() {
        struct Echo;
        impl meh_protocol::mcp::Backend for Echo {
            fn invoke(
                &self,
                name: &str,
                _: serde_json::Value,
            ) -> anyhow::Result<serde_json::Value> {
                Ok(serde_json::json!({"name": name}))
            }
        }
        let (address_tx, address_rx) = mpsc::sync_channel(1);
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
        let mut config = AppConfig::default();
        config.skills.load_global_agents_dir = false;
        config.skills.load_global_meh_dir = false;
        config.skills.load_compat_files = false;
        config.general.default_provider = Some("test".into());
        config.providers.push(ProviderConfig {
            id: "test".into(),
            display_name: "test".into(),
            kind: ProviderKind::CustomCli,
            enabled: true,
            base_url: None,
            default_model: Some("m".into()),
            command: Some("unused".into()),
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        let host = ProtocolHost::new(config);
        use agent_client_protocol::v1::schema::{HttpHeader, McpServer, McpServerHttp};
        let server = McpServer::Http(
            McpServerHttp::new("remote", format!("http://{address}/mcp")).headers(vec![
                HttpHeader::new("Authorization", "Bearer fixture-secret"),
            ]),
        );
        let id = host
            .new_session(NewSessionRequest::new(dir.path()).mcp_servers(vec![server]))
            .unwrap();
        let session = host.sessions.lock().unwrap().get(&id).cloned().unwrap();
        let guard = session.lock().unwrap();
        let client = &guard.conversation.mcp.as_ref().unwrap().0;
        let tool = client
            .tools()
            .iter()
            .find(|tool| tool.description.contains("meh_usage_summary"))
            .unwrap();
        assert!(client
            .call(&tool.name, serde_json::json!({}))
            .unwrap()
            .contains("meh_usage_summary"));
        drop(guard);
        drop(session);
        drop(host);
        let _ = stop_tx.send(());
        worker.join().unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn acp_client_stdio_mcp_runs_in_session_directory_and_exposes_tools() {
        use agent_client_protocol::v1::schema::{McpServer, McpServerStdio};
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
        result = {'protocolVersion': msg['params']['protocolVersion'], 'capabilities': {'tools': {}}, 'serverInfo': {'name':'fixture','version':'1'}}
    elif msg['method'] == 'tools/list':
        result = {'tools':[{'name':'example','description':'fixture','inputSchema':{'type':'object','properties':{}}}]}
    elif msg['method'] == 'tools/call':
        result = {'content':[{'type':'text','text':'fixture result'}]}
    else:
        result = {}
    print(json.dumps({'jsonrpc':'2.0','id':msg['id'],'result':result}), flush=True)
"#).unwrap();
        let mut config = AppConfig::default();
        config.skills.load_global_agents_dir = false;
        config.skills.load_global_meh_dir = false;
        config.skills.load_compat_files = false;
        config.general.default_provider = Some("test".into());
        config.providers.push(ProviderConfig {
            id: "test".into(),
            display_name: "test".into(),
            kind: ProviderKind::CustomCli,
            enabled: true,
            base_url: None,
            default_model: Some("m".into()),
            command: Some("printf".into()),
            args: vec!["%s".into(), "{{prompt}}".into()],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        let host = ProtocolHost::new(config);
        let server = McpServer::Stdio(
            McpServerStdio::new("fixture", python)
                .args(vec!["-u".into(), script.to_string_lossy().into_owned()]),
        );
        let id = host
            .new_session(NewSessionRequest::new(dir.path()).mcp_servers(vec![server]))
            .unwrap();
        let session = host.sessions.lock().unwrap().get(&id).cloned().unwrap();
        let guard = session.lock().unwrap();
        let tools = guard.conversation.mcp.as_ref().unwrap().0.tools();
        assert_eq!(tools.len(), 1);
        assert!(tools[0].description.contains("fixture / example"));
        let result = guard
            .conversation
            .mcp
            .as_ref()
            .unwrap()
            .0
            .call(&tools[0].name, serde_json::json!({}))
            .unwrap();
        assert!(result.contains("fixture result"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("server-cwd")).unwrap(),
            dir.path().canonicalize().unwrap().to_string_lossy()
        );
        drop(guard);
        drop(session);
        drop(host);
    }
    #[test]
    fn acp_tool_approval_controls_file_change() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        for allowed in [true, false] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                for turn in 0..2 {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut buffer = [0; 4096];
                    loop {
                        let count = socket.read(&mut buffer).unwrap();
                        if count == 0 {
                            break;
                        }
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
                                break;
                            }
                        }
                    }
                    let event = if turn == 0 {
                        serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"write_file","arguments":"{\"path\":\"result\",\"content\":\"written\"}"}}]}}]})
                    } else {
                        let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                        let body: serde_json::Value =
                            serde_json::from_slice(&bytes[split + 4..]).unwrap();
                        let result = body["messages"].as_array().unwrap().last().unwrap()
                            ["content"]
                            .as_str()
                            .unwrap();
                        assert_eq!(result.contains("not permitted"), !allowed);
                        serde_json::json!({"choices":[{"delta":{"content":"done"}}]})
                    };
                    let body = format!("data: {event}\n\ndata: [DONE]\n\n");
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let mut config = AppConfig::default();
            config.skills.load_global_agents_dir = false;
            config.skills.load_global_meh_dir = false;
            config.skills.load_compat_files = false;
            config.general.default_permission_mode = "ask".into();
            config.general.default_provider = Some("test".into());
            config.providers.push(ProviderConfig {
                id: "test".into(),
                display_name: "test".into(),
                kind: ProviderKind::OpenAiCompat,
                enabled: true,
                base_url: Some(format!("http://{address}/v1")),
                default_model: Some("m".into()),
                command: None,
                args: vec![],
                auth_method: meh_core::AuthMethod::None,
                reset_ticket_supported: false,
            });
            let host = ProtocolHost::new(config);
            let id = host
                .new_session(NewSessionRequest::new(dir.path()))
                .unwrap();
            let count = Arc::new(AtomicUsize::new(0));
            let called = count.clone();
            let (stop, updates) = acp_turn(
                &host,
                PromptRequest::new(id, vec![ContentBlock::Text(TextContent::new("work"))]),
                move |update| {
                    // The approval is attached to the running tool's card.
                    assert_eq!(update.tool_call_id.to_string(), "call-1");
                    assert_eq!(update.fields.title.as_deref(), Some("write_file: result"));
                    assert_eq!(update.fields.raw_input.as_ref().unwrap()["path"], "result");
                    called.fetch_add(1, Ordering::SeqCst);
                    allowed
                },
            );
            assert_eq!(stop.unwrap(), StopReason::EndTurn);
            assert_eq!(meh_protocol::acp::agent_text(&updates), "done");
            assert_eq!(count.load(Ordering::SeqCst), 1);
            let started = updates.iter().any(|u| {
                matches!(u, SessionUpdate::ToolCall(call)
                    if call.tool_call_id.to_string() == "call-1"
                        && call.status == ToolCallStatus::InProgress)
            });
            let finished = updates.iter().find_map(|u| match u {
                SessionUpdate::ToolCallUpdate(update)
                    if update.tool_call_id.to_string() == "call-1" =>
                {
                    update.fields.status
                }
                _ => None,
            });
            assert!(started);
            assert_eq!(
                finished,
                Some(if allowed {
                    ToolCallStatus::Completed
                } else {
                    ToolCallStatus::Failed
                })
            );
            assert_eq!(dir.path().join("result").exists(), allowed);
            server.join().unwrap();
        }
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
        let mut supplied = std::collections::BTreeMap::new();
        supplied.insert(
            "same".into(),
            meh_protocol::mcp::ServerConfig::Stdio {
                command: "/no/client".into(),
                args: vec![],
                env: Default::default(),
            },
        );
        assert!(merged_mcp_servers(dir.path(), supplied).is_err());
    }
    #[test]
    #[cfg(unix)]
    fn nested_acp_permission_uses_outer_turn_and_session_directory() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let python = std::path::Path::new("/usr/bin/python3");
        if !python.exists() {
            return;
        }
        for (mode, allow, expected) in [
            ("ask", true, "yes"),
            ("ask", false, "no"),
            ("plan", true, "no"),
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
            let mut config = AppConfig::default();
            config.skills.load_global_agents_dir = false;
            config.skills.load_global_meh_dir = false;
            config.skills.load_compat_files = false;
            config.general.default_permission_mode = mode.into();
            config.general.default_provider = Some("nested".into());
            config.providers.push(ProviderConfig {
                id: "nested".into(),
                display_name: "nested".into(),
                kind: ProviderKind::AcpAgent,
                enabled: true,
                base_url: None,
                default_model: Some("m".into()),
                command: Some(python.to_string_lossy().into_owned()),
                args: vec!["-u".into(), script.to_string_lossy().into_owned()],
                auth_method: meh_core::AuthMethod::None,
                reset_ticket_supported: false,
            });
            std::fs::create_dir_all(dir.path().join(".meh")).unwrap();
            std::fs::write(dir.path().join(".meh/mcp.json"), r#"{"mcpServers":{"configured":{"command":"/no/configured-server","args":["configured-arg"]}}}"#).unwrap();
            let extra = tempfile::tempdir().unwrap();
            let host = ProtocolHost::new(config);
            use agent_client_protocol::v1::schema::{
                EnvVariable, HttpHeader, McpServer, McpServerHttp, McpServerStdio,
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
                .unwrap();
            let count = Arc::new(AtomicUsize::new(0));
            let called = count.clone();
            let (stop, updates) = acp_turn(
                &host,
                PromptRequest::new(id, vec![ContentBlock::Text(TextContent::new("work"))]),
                move |update| {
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
                },
            );
            assert_eq!(stop.unwrap(), StopReason::EndTurn);
            assert_eq!(meh_protocol::acp::agent_text(&updates), expected);
            assert_eq!(count.load(Ordering::SeqCst), usize::from(mode == "ask"));
            assert_eq!(
                std::fs::read_to_string(dir.path().join("nested-cwd")).unwrap(),
                dir.path().canonicalize().unwrap().to_string_lossy()
            );
            let servers: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.path().join("nested-mcp")).unwrap())
                    .unwrap();
            let servers = servers.as_array().unwrap();
            let client = servers
                .iter()
                .find(|server| server["name"] == "client")
                .unwrap();
            assert_eq!(client["command"], "/no/client-server");
            assert_eq!(client["args"][0], "client-arg");
            assert_eq!(client["env"][0]["name"], "EXAMPLE");
            assert_eq!(client["env"][0]["value"], "value");
            assert!(servers.iter().any(|server| server["name"] == "configured"));
            let roots: Vec<std::path::PathBuf> =
                serde_json::from_slice(&std::fs::read(dir.path().join("nested-roots")).unwrap())
                    .unwrap();
            assert_eq!(roots, vec![extra.path().canonicalize().unwrap()]);
            let http = servers
                .iter()
                .find(|server| server["name"] == "http-client")
                .unwrap();
            assert_eq!(http["url"], "http://127.0.0.1:1/mcp");
            assert_eq!(http["headers"][0]["name"], "authorization");
            assert_eq!(http["headers"][0]["value"], "Bearer test-secret");
        }
    }
    #[test]
    fn acp_session_preserves_history_and_uses_session_project_instructions() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let count = socket.read(&mut buffer).unwrap();
                    if count == 0 {
                        break;
                    }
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
                            break;
                        }
                    }
                }
                let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes[split + 4..]).unwrap();
                requests.push(body);
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\ndata: [DONE]\n\n";
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
            requests
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".meh")).unwrap();
        std::fs::write(dir.path().join(".meh/MEOW.md"), "project instruction").unwrap();
        let mut config = AppConfig::default();
        config.skills.load_global_agents_dir = false;
        config.skills.load_global_meh_dir = false;
        config.skills.load_compat_files = false;
        config.general.default_provider = Some("test".into());
        config.providers.push(ProviderConfig {
            id: "test".into(),
            display_name: "test".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: Some(format!("http://{address}/v1")),
            default_model: Some("m".into()),
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        let extra = tempfile::tempdir().unwrap();
        std::fs::write(extra.path().join("resource"), "shared").unwrap();
        let host = ProtocolHost::new(config);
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
            .unwrap();
        let second = host
            .new_session(NewSessionRequest::new(dir.path()))
            .unwrap();
        {
            let sessions = host.sessions.lock().unwrap();
            assert_eq!(
                sessions[&first]
                    .lock()
                    .unwrap()
                    .conversation
                    .engine
                    .read_file(extra.path().join("resource"))
                    .unwrap(),
                b"shared"
            );
            assert!(sessions[&second]
                .lock()
                .unwrap()
                .conversation
                .engine
                .read_file(extra.path().join("resource"))
                .is_err());
        }
        let prompt = |session: &str, text: &str| {
            PromptRequest::new(
                session.to_owned(),
                vec![ContentBlock::Text(TextContent::new(text))],
            )
        };
        assert_eq!(acp_answer(&host, prompt(&first, "first")), "answer");
        assert_eq!(acp_answer(&host, prompt(&first, "second")), "answer");
        assert_eq!(acp_answer(&host, prompt(&second, "independent")), "answer");
        let requests = server.join().unwrap();
        assert!(requests[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("project instruction"));
        assert!(requests[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains(
                &extra
                    .path()
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            ));
        assert!(!requests[2]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains(
                &extra
                    .path()
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            ));
        assert_eq!(requests[1]["messages"].as_array().unwrap().len(), 4);
        assert_eq!(requests[1]["messages"][1]["content"], "first");
        assert_eq!(requests[1]["messages"][2]["content"], "answer");
        assert_eq!(requests[1]["messages"][3]["content"], "second");
        assert_eq!(requests[2]["messages"].as_array().unwrap().len(), 2);
        assert_eq!(requests[2]["messages"][1]["content"], "independent");
    }
    #[test]
    fn external_ticket_record_is_persisted_and_never_guesses_quota() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let db = SqliteHistoryStore::open(&path).unwrap();
        let mut config = AppConfig::default();
        config.providers.push(ProviderConfig {
            id: "p".into(),
            display_name: "p".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        assert!(
            record_external_ticket_in_store(&config, &db, "unknown", "ticket", "", 42).is_err()
        );
        assert!(record_external_ticket_in_store(&config, &db, "p", "  ", "", 42).is_err());
        let event =
            record_external_ticket_in_store(&config, &db, "p", "bonus", "verified outside", 42)
                .unwrap();
        assert_eq!(event.kind, ResetEventKind::ManualTicket);
        assert!(event.note.contains("used externally"));
        drop(db);
        let reopened = SqliteHistoryStore::open(&path).unwrap();
        let events = reopened
            .list_reset_events(Some(ResetEventKind::ManualTicket), Some("p"), 10)
            .unwrap();
        assert_eq!(events, vec![event]);
        assert!(reopened.list_provider_statuses().unwrap().is_empty());
    }
    #[test]
    fn sink_persists_reset_event() {
        let db = SqliteHistoryStore::open_in_memory().unwrap();
        let event = ResetEvent::new("p", ResetEventKind::SpecialDetected, "5h", "recovered", 42);
        Sink(&db).record(&event).unwrap();
        assert_eq!(db.list_reset_events(None, None, 10).unwrap(), vec![event]);
    }

    #[test]
    fn login_probes_then_saves_secret_outside_config() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            assert!(String::from_utf8_lossy(&buf[..n])
                .to_ascii_lowercase()
                .contains("authorization: bearer secret-test"));
            let body = r#"{"data":[{"id":"m"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = meh_tui::dashboard::LoginSubmission {
            template: 0,
            id: "local".into(),
            endpoint: format!("http://{address}/v1"),
            model: "m".into(),
            secret: "secret-test".into(),
        };
        let (_, provider) = register_provider_at(&form, &path, secrets.clone()).unwrap();
        server.join().unwrap();
        assert_eq!(provider.id, "local");
        assert_eq!(
            secrets.get_secret("local").unwrap().as_deref(),
            Some("secret-test")
        );
        assert!(!std::fs::read_to_string(path)
            .unwrap()
            .contains("secret-test"));
    }

    fn login_form(
        template: usize,
        id: &str,
        endpoint: &str,
        secret: &str,
    ) -> meh_tui::dashboard::LoginSubmission {
        meh_tui::dashboard::LoginSubmission {
            template,
            id: id.into(),
            endpoint: endpoint.into(),
            model: "m".into(),
            secret: secret.into(),
        }
    }

    fn login_error(result: anyhow::Result<(AppConfig, ProviderConfig)>) -> String {
        match result {
            Ok((_, provider)) => panic!("login unexpectedly succeeded for {}", provider.id),
            Err(error) => format!("{error:#}"),
        }
    }

    /// Writes a default config so "unchanged" can be checked byte-for-byte.
    fn seed_config(path: &Path) -> Vec<u8> {
        AppConfig::default().save_to_path(path).unwrap();
        std::fs::read(path).unwrap()
    }

    /// One-shot mock for the Gemini `GET /v1/models` probe. Joining the handle
    /// surfaces any assertion failure about the request it received.
    fn spawn_gemini_models_server(
        expected_bearer: &'static str,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            assert!(
                request.starts_with("get /v1/models "),
                "unexpected probe request: {request}"
            );
            assert!(request.contains(&format!("authorization: bearer {expected_bearer}")));
            let body = r#"{"data":[{"id":"gemini-test-model"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        (format!("http://{address}/v1"), handle)
    }

    #[test]
    fn gemini_login_saves_kind_and_keeps_secret_out_of_config() {
        let (base_url, server) = spawn_gemini_models_server("gemini-secret-test");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(6, "gemini", &base_url, "gemini-secret-test");
        let outcome = register_provider_at(&form, &path, secrets.clone());
        server
            .join()
            .expect("mock Gemini server rejected the probe request");
        let (config, provider) = outcome.unwrap();
        assert_eq!(provider.id, "gemini");
        assert_eq!(provider.kind, ProviderKind::Gemini);
        assert_eq!(provider.auth_method, meh_core::AuthMethod::ApiKey);
        assert_eq!(provider.base_url.as_deref(), Some(base_url.as_str()));
        assert!(config
            .providers
            .iter()
            .any(|p| p.id == "gemini" && p.kind == ProviderKind::Gemini));
        let saved = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(saved.providers.len(), 1);
        assert_eq!(saved.providers[0].id, "gemini");
        assert_eq!(saved.providers[0].kind, ProviderKind::Gemini);
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("gemini-secret-test"));
        assert_eq!(
            secrets.get_secret("gemini").unwrap().as_deref(),
            Some("gemini-secret-test")
        );
    }

    #[test]
    fn acp_login_requires_command() {
        for endpoint in ["", "   "] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let before = seed_config(&path);
            let secrets = Arc::new(InMemoryCredentialStore::default());
            let form = login_form(7, "agent", endpoint, "");
            let error = login_error(register_provider_at(&form, &path, secrets.clone()));
            assert!(error.contains("Agent command is required"), "{error}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(secrets.get_secret("agent").unwrap(), None);
        }
    }

    #[test]
    fn acp_login_with_missing_binary_fails_and_leaves_config_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let before = seed_config(&path);
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let missing = dir.path().join("no-such-acp-agent");
        let form = login_form(7, "agent", &missing.to_string_lossy(), "");
        let error = login_error(register_provider_at(&form, &path, secrets.clone()));
        assert!(error.contains("Provider probe returned"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(AppConfig::load_from_path(&path)
            .unwrap()
            .providers
            .is_empty());
        assert_eq!(secrets.get_secret("agent").unwrap(), None);
    }

    #[test]
    fn acp_login_never_stores_secret() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let missing = dir.path().join("no-such-acp-agent");
        let form = login_form(
            7,
            "agent",
            &missing.to_string_lossy(),
            "acp-secret-test-value",
        );
        let result = register_provider_at(&form, &path, secrets.clone());
        assert!(result.is_err());
        assert_eq!(secrets.get_secret("agent").unwrap(), None);
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!on_disk.contains("acp-secret-test-value"));
    }

    /// Minimal ACP agent that answers `initialize` and `session/new`, which is all the
    /// login probe needs to reach `Ready`.
    #[cfg(unix)]
    const FAKE_ACP_LOGIN_AGENT: &str = r#"import json, sys
def send(value): print(json.dumps(value), flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    if method == 'initialize':
        send({'jsonrpc':'2.0','id':msg['id'],'result':{'protocolVersion':1,'agentCapabilities':{'sessionCapabilities':{'additionalDirectories':{}}}}})
    elif method == 'session/new':
        send({'jsonrpc':'2.0','id':msg['id'],'result':{'sessionId':'login-probe'}})
"#;

    #[test]
    fn acp_login_splits_command_and_arguments() {
        let python = std::path::Path::new("/usr/bin/python3");
        if !python.exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_acp_agent.py");
        std::fs::write(&script, FAKE_ACP_LOGIN_AGENT).unwrap();
        let endpoint = format!("{}  -u {}", python.display(), script.display());
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(7, "args-agent", &endpoint, "");
        let (_, provider) = register_provider_at(&form, &path, secrets).unwrap();
        assert_eq!(provider.command.as_deref(), Some("/usr/bin/python3"));
        assert_eq!(
            provider.args,
            vec!["-u".to_string(), script.display().to_string()]
        );
    }

    #[test]
    #[cfg(unix)]
    fn acp_login_with_fake_agent_registers_without_secret() {
        use std::os::unix::fs::PermissionsExt;
        let python = std::path::Path::new("/usr/bin/python3");
        if !python.exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-acp-agent");
        std::fs::write(
            &script,
            format!("#!{} -u\n{}", python.display(), FAKE_ACP_LOGIN_AGENT),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let command = script.to_string_lossy().into_owned();
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(7, "fake-agent", &command, "acp-secret-test-value");
        let (config, provider) = register_provider_at(&form, &path, secrets.clone()).unwrap();
        assert_eq!(provider.id, "fake-agent");
        assert_eq!(provider.kind, ProviderKind::AcpAgent);
        assert_eq!(provider.auth_method, meh_core::AuthMethod::None);
        assert_eq!(provider.command.as_deref(), Some(command.as_str()));
        assert_eq!(provider.base_url, None);
        assert!(config.providers.iter().any(|p| p.id == "fake-agent"));
        let saved = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(saved.providers.len(), 1);
        assert_eq!(saved.providers[0].kind, ProviderKind::AcpAgent);
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("acp-secret-test-value"));
        assert_eq!(secrets.get_secret("fake-agent").unwrap(), None);
    }

    #[test]
    fn opencode_login_template_with_empty_endpoint_uses_discovered_binary() {
        // The login probe runs `opencode --version` for real, so this needs an installed
        // OpenCode on PATH or in ~/.opencode/bin (the same lookup the adapter uses).
        let installed = meh_providers::opencode::resolve_opencode_binary(
            None,
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .as_deref(),
        );
        if installed == Path::new("opencode") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(9, "oc", "", "");
        let (_, provider) = register_provider_at(&form, &path, secrets.clone()).unwrap();
        assert_eq!(provider.kind, ProviderKind::OpenCodeCli);
        assert_eq!(provider.auth_method, meh_core::AuthMethod::CliSession);
        assert_eq!(provider.command, None);
        assert_eq!(provider.base_url, None);
        assert_eq!(secrets.get_secret("oc").unwrap(), None);
        let saved = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(saved.providers.len(), 1);
        assert_eq!(saved.providers[0].command, None);
    }

    #[cfg(unix)]
    #[test]
    fn opencode_login_template_stores_explicit_endpoint_as_command() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("opencode");
        std::fs::write(&binary, "#!/bin/sh\necho 1.4.2\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let endpoint = binary.to_string_lossy().into_owned();
        let path = dir.path().join("config.toml");
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(9, "oc", &endpoint, "");
        let (_, provider) = register_provider_at(&form, &path, secrets.clone()).unwrap();
        assert_eq!(provider.kind, ProviderKind::OpenCodeCli);
        assert_eq!(provider.auth_method, meh_core::AuthMethod::CliSession);
        assert_eq!(provider.command.as_deref(), Some(endpoint.as_str()));
        assert_eq!(provider.base_url, None);
        assert_eq!(secrets.get_secret("oc").unwrap(), None);
        let saved = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(
            saved.providers[0].command.as_deref(),
            Some(endpoint.as_str())
        );
    }

    #[test]
    fn chatgpt_template_uses_oauth_flow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let before = seed_config(&path);
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(3, "chatgpt", "", "");
        let error = login_error(register_provider_at(&form, &path, secrets.clone()));
        assert!(error.contains("browser sign-in flow"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(secrets.get_secret("chatgpt").unwrap(), None);
    }

    #[test]
    fn unknown_template_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let before = seed_config(&path);
        let secrets = Arc::new(InMemoryCredentialStore::default());
        let form = login_form(42, "mystery", "http://127.0.0.1:9/v1", "mystery-secret");
        let error = login_error(register_provider_at(&form, &path, secrets.clone()));
        assert!(error.contains("Unknown login template"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(secrets.get_secret("mystery").unwrap(), None);
    }

    #[test]
    fn acp_host_exposes_and_switches_configured_models() {
        use agent_client_protocol::v1::schema::{
            NewSessionRequest, SessionConfigKind, SessionConfigOptionCategory,
            SessionConfigSelectOptions, SetSessionConfigOptionRequest,
        };
        use meh_protocol::acp::Backend;

        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.general.default_model = Some("p1:claude-opus-5-5".into());
        config.providers.push(meh_core::ProviderConfig {
            id: "p1".into(),
            display_name: "Provider One".into(),
            kind: ProviderKind::AnthropicCompat,
            enabled: true,
            base_url: Some("http://127.0.0.1:1".into()),
            default_model: Some("claude-opus-5-5".into()),
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        config.providers.push(meh_core::ProviderConfig {
            id: "p2".into(),
            display_name: "Provider Two".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: Some("http://127.0.0.1:1".into()),
            default_model: Some("gpt-6.2-sol".into()),
            command: None,
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });

        let host = ProtocolHost::new(config);
        let session_id = host
            .new_session(NewSessionRequest::new(dir.path().to_path_buf()))
            .unwrap();
        let options = host.session_config_options(&session_id);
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
        // One group per provider, so clients show every provider, not just the first.
        let SessionConfigSelectOptions::Grouped(groups) = &select.options else {
            panic!("expected provider-grouped options");
        };
        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Provider One", "Provider Two"]);
        assert_eq!(groups[0].options[0].value.to_string(), "p1:claude-opus-5-5");
        assert_eq!(groups[1].options[0].value.to_string(), "p2:gpt-6.2-sol");

        let updated = host
            .set_session_config_option(SetSessionConfigOptionRequest::new(
                session_id.clone(),
                "model",
                "p2:gpt-6.2-sol",
            ))
            .unwrap();
        let SessionConfigKind::Select(updated_select) = &updated[0].kind else {
            panic!("expected model select option");
        };
        assert_eq!(updated_select.current_value.to_string(), "p2:gpt-6.2-sol");
        {
            // Selecting a model is cheap: nothing is started until the next prompt.
            let session = host.session(&session_id).unwrap();
            let session = session.lock().unwrap();
            assert_eq!(session.provider.id, "p2");
            assert!(session.adapter.is_none());
        }

        let effort_updated = host
            .set_session_config_option(SetSessionConfigOptionRequest::new(
                session_id, "effort", "high",
            ))
            .unwrap();
        let SessionConfigKind::Select(effort_select) = &effort_updated[1].kind else {
            panic!("expected effort select option");
        };
        assert_eq!(effort_select.current_value.to_string(), "high");
    }
}
