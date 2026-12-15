//! `meh --acp`: Meow Harness as an Agent Client Protocol agent for T3 Code, Zed, JetBrains
//! and other ACP clients.
//!
//! Each session runs meh's own tool loop (or a configured CLI/ACP agent) in the client's
//! workspace with the client's MCP servers, streams tool cards with diffs and a live plan,
//! asks the client before risky operations (with "always allow" per session), and is saved
//! under `~/.meh/acp-sessions/` so the client can load or resume it after a restart.
mod models;
mod render;
mod session;
mod store;
#[cfg(test)]
mod tests;

use super::{AppConfig, ApprovalRequest, MehError, ProviderKind, TurnEvent, TurnIo};
use agent_client_protocol::v1::schema::{
    AgentCapabilities, Diff, InitializeRequest, ListSessionsRequest, ListSessionsResponse,
    LoadSessionRequest, McpCapabilities, McpServer, NewSessionRequest, Notice, NoticeSeverity,
    PromptCapabilities, PromptRequest, ResumeSessionRequest,
    SessionAdditionalDirectoriesCapabilities, SessionCapabilities, SessionCloseCapabilities,
    SessionConfigOption, SessionInfo, SessionListCapabilities, SessionResumeCapabilities,
    SessionSystemPromptCapabilities, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionModeRequest, StopReason, SystemPrompt, SystemPromptMode, UsageUpdate,
};
use meh_protocol::acp::{Approval, PromptTurn, SessionSetup};
use session::{grant_for, mode_state, AcpSession, Mode, Selection, SessionSpec};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use store::{iso8601, SessionStore};

/// What the client told us about itself in `initialize`.
#[derive(Debug, Clone, Default)]
struct ClientContext {
    name: Option<String>,
    /// The client accepts `notice` session updates.
    notices: bool,
}

/// Session registry and model catalog behind `meh --acp`.
pub(super) struct AcpHost {
    config: AppConfig,
    sessions: Mutex<HashMap<String, Arc<AcpSession>>>,
    models: Arc<models::ModelCatalog>,
    store: SessionStore,
    client: Mutex<ClientContext>,
}

fn now() -> i64 {
    super::now()
}

/// A readable client name: its `title`, or a known product name for its `name`.
fn client_name(info: &agent_client_protocol::v1::schema::Implementation) -> String {
    if let Some(title) = info
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return title.to_string();
    }
    match info.name.to_ascii_lowercase().as_str() {
        "t3-code" | "t3code" | "t3" => "T3 Code".into(),
        "zed" => "Zed".into(),
        _ => info.name.clone(),
    }
}

/// Text of an ACP `systemPrompt`; only `append` is supported.
fn system_prompt_text(prompt: Option<SystemPrompt>) -> anyhow::Result<Option<String>> {
    let Some(prompt) = prompt else {
        return Ok(None);
    };
    anyhow::ensure!(
        prompt.mode == SystemPromptMode::Append,
        "only the `append` system prompt mode is supported"
    );
    let mut text = Vec::new();
    for block in prompt.content {
        match block {
            agent_client_protocol::v1::schema::ContentBlock::Text(t) => text.push(t.text),
            _ => anyhow::bail!("system prompts may only contain text"),
        }
    }
    let text = text.join("\n");
    Ok((!text.trim().is_empty()).then_some(text))
}

/// Validate a session's workspace and convert the client's MCP servers.
fn workspace(
    cwd: PathBuf,
    additional_directories: Vec<PathBuf>,
    mcp_servers: Vec<McpServer>,
) -> anyhow::Result<(
    PathBuf,
    Vec<PathBuf>,
    BTreeMap<String, meh_protocol::mcp::ServerConfig>,
)> {
    if !cwd.is_absolute() {
        anyhow::bail!("session working directory must be absolute");
    }
    let mut client_servers = BTreeMap::new();
    for server in mcp_servers {
        let (name, config) = match server {
            McpServer::Stdio(server) => {
                if server.name.trim().is_empty() || !server.command.is_absolute() {
                    anyhow::bail!("MCP server requires a name and an absolute command path");
                }
                let command = server
                    .command
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("MCP command path is not valid UTF-8"))?
                    .to_owned();
                let mut env = BTreeMap::new();
                for var in server.env {
                    if env.insert(var.name, var.value).is_some() {
                        anyhow::bail!("duplicate MCP environment variable");
                    }
                }
                (
                    server.name,
                    meh_protocol::mcp::ServerConfig::Stdio {
                        command,
                        args: server.args,
                        env,
                    },
                )
            }
            McpServer::Http(server) => {
                if server.name.trim().is_empty() {
                    anyhow::bail!("MCP server requires a name");
                }
                let config = meh_protocol::mcp::ServerConfig::http_with_headers(
                    server.url,
                    server.headers.into_iter().map(|h| (h.name, h.value)),
                )?;
                (server.name, config)
            }
            _ => anyhow::bail!("this MCP transport is not supported by meh"),
        };
        if client_servers.insert(name, config).is_some() {
            anyhow::bail!("duplicate client MCP server name");
        }
    }
    let cwd = cwd.canonicalize()?;
    if !cwd.is_dir() {
        anyhow::bail!("session working directory must be a directory");
    }
    let mut roots = Vec::new();
    for root in additional_directories {
        if !root.is_absolute() {
            anyhow::bail!("additional workspace root must be absolute");
        }
        let root = root.canonicalize()?;
        if !root.is_dir() {
            anyhow::bail!("additional workspace root must be a directory");
        }
        if root != cwd && !roots.contains(&root) {
            roots.push(root);
        }
    }
    Ok((cwd, roots, client_servers))
}

/// Providers whose turns run meh's own tool loop (and so report context usage).
fn runs_meh_loop(kind: ProviderKind) -> bool {
    matches!(
        kind,
        ProviderKind::OpenAiCompat
            | ProviderKind::AnthropicCompat
            | ProviderKind::Grok
            | ProviderKind::Gemini
            | ProviderKind::ChatGptOAuth
    )
}

impl AcpHost {
    pub fn new(config: AppConfig) -> Self {
        Self::with_store(config, SessionStore::new(SessionStore::default_dir()))
    }

    fn with_store(config: AppConfig, store: SessionStore) -> Self {
        Self {
            config,
            sessions: Mutex::default(),
            models: Arc::new(models::ModelCatalog::new()),
            store,
            client: Mutex::default(),
        }
    }

    fn client(&self) -> ClientContext {
        self.client.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// How the system prompt names the client; never the TUI, even if it sent no name.
    fn client_label(&self) -> String {
        self.client()
            .name
            .unwrap_or_else(|| "an ACP client".to_string())
    }

    /// Save selection changes now, unless a turn is running (it saves when it ends).
    fn persist_if_idle(&self, session: &AcpSession) {
        if let Ok(engine) = session.engine.try_lock() {
            self.persist(session, &engine);
        }
    }

    fn session(&self, id: &str) -> anyhow::Result<Arc<AcpSession>> {
        self.sessions
            .lock()
            .map_err(|_| anyhow::anyhow!("session registry unavailable"))?
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown session `{id}`; start a new session"))
    }

    fn enabled_provider(&self, id: &str) -> Option<meh_core::ProviderConfig> {
        self.config
            .providers
            .iter()
            .find(|p| p.id == id && p.enabled)
            .cloned()
    }

    /// Provider and model for a new session: the active model, else the default provider's
    /// default model, else the first enabled provider.
    fn initial_selection(&self) -> anyhow::Result<Selection> {
        let mode = Mode::from_config(&self.config);
        let effort = self.config.general.reasoning_effort;
        if let Some(active) = self.config.active_model_ref() {
            if let Some(provider) = self.enabled_provider(&active.provider_id) {
                return Ok(Selection {
                    provider,
                    model: active.model_id,
                    effort,
                    mode,
                });
            }
        }
        let provider = self
            .config
            .general
            .default_provider
            .as_deref()
            .and_then(|id| self.enabled_provider(id))
            .or_else(|| self.config.providers.iter().find(|p| p.enabled).cloned())
            .ok_or_else(|| {
                anyhow::anyhow!("no enabled provider configured; run `meh` and add one with /login")
            })?;
        let model = provider
            .default_model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                // Nothing configured: the first model the provider itself reports.
                self.models
                    .entries(&self.config)
                    .into_iter()
                    .find(|e| e.provider_id == provider.id)
                    .map(|e| e.info.id)
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "provider '{}' reported no models; check its endpoint or set a default model",
                    provider.id
                )
            })?;
        Ok(Selection {
            provider,
            model,
            effort,
            mode,
        })
    }

    fn setup(&self, session: &AcpSession) -> SessionSetup {
        let selection = session.selection();
        SessionSetup {
            session_id: session.id.clone(),
            modes: Some(mode_state(selection.mode)),
            config_options: self.config_options(&selection),
        }
    }

    fn config_options(&self, selection: &Selection) -> Vec<SessionConfigOption> {
        self.models.config_options(
            &self.config,
            &selection.provider.id,
            &selection.model,
            selection.effort,
        )
    }

    /// Build a session off the ACP runtime (MCP clients start their own) and register it.
    fn open(&self, spec: SessionSpec) -> anyhow::Result<Arc<AcpSession>> {
        let config = self.config.clone();
        let session = std::thread::spawn(move || AcpSession::build(&config, spec))
            .join()
            .map_err(|_| anyhow::anyhow!("session setup failed"))??;
        let session = Arc::new(session);
        self.sessions
            .lock()
            .map_err(|_| anyhow::anyhow!("session registry unavailable"))?
            .insert(session.id.clone(), session.clone());
        Ok(session)
    }

    /// Reopen a stored session (or return the live one) for `session/load` and `resume`.
    fn reopen(
        &self,
        id: &str,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        system_prompt: Option<SystemPrompt>,
    ) -> anyhow::Result<Arc<AcpSession>> {
        if let Ok(live) = self.session(id) {
            return Ok(live);
        }
        let record = self
            .store
            .load(id)?
            .ok_or_else(|| anyhow::anyhow!("unknown session `{id}`"))?;
        let (cwd, additional_roots, client_servers) =
            workspace(cwd, additional_directories, mcp_servers)?;
        let mut selection = self.initial_selection()?;
        if let Some(provider) = self.enabled_provider(&record.provider_id) {
            selection.provider = provider;
            selection.model = record.model.clone();
        }
        if let Some(effort) = meh_core::ReasoningEffort::parse(&record.effort) {
            selection.effort = effort;
        }
        if let Some(mode) = Mode::parse(&record.mode) {
            selection.mode = mode;
        }
        let mut client_instructions = record.client_instructions;
        if let Some(extra) = system_prompt_text(system_prompt)? {
            match &mut client_instructions {
                Some(existing) if existing.contains(&extra) => {}
                Some(existing) => existing.push_str(&format!("\n\n{extra}")),
                None => client_instructions = Some(extra),
            }
        }
        self.open(SessionSpec {
            id: record.id,
            cwd,
            additional_roots,
            client_servers,
            selection,
            client: Some(self.client_label()),
            client_instructions,
            created_at: record.created_at,
            title: record.title,
            history: record.history,
            todos: record.todos,
        })
    }

    fn persist(&self, session: &AcpSession, engine: &session::Engine) {
        if let Err(error) = self.store.save(&session.record(engine, now())) {
            eprintln!("meh: could not save ACP session {}: {error:#}", session.id);
        }
    }

    /// Run one turn on a plain thread (MCP and provider clients may start runtimes).
    fn run_prompt(
        &self,
        session: &AcpSession,
        instructions: Option<String>,
        text: String,
        turn: &PromptTurn,
    ) -> anyhow::Result<StopReason> {
        let mut engine = session
            .engine
            .lock()
            .map_err(|_| anyhow::anyhow!("session is unavailable"))?;
        if turn.is_cancelled() {
            return Ok(StopReason::Cancelled);
        }
        // Read after taking the turn lock: a mode or model change made while an earlier turn
        // ran applies to this one.
        let selection = session.selection();
        if let Some(instructions) = instructions {
            AcpSession::add_client_instructions(&mut engine, &instructions);
        }
        if let Ok(mut title) = session.title.lock() {
            if title.is_none() {
                *title = render::title_from(&text);
            }
        }
        session.prepare(&self.config, &mut engine, &selection)?;
        self.report_failures(&mut engine, turn);
        let cancel = turn.cancel_flag();
        engine
            .conversation
            .engine
            .set_cancel_flag(Some(cancel.clone()));
        let current: Arc<Mutex<Option<String>>> = Arc::default();
        // Permission requests of a nested ACP agent join the running turn's tool card.
        let nested_approval: meh_protocol::acp::ApprovalHandler = {
            let turn = turn.clone();
            let current = current.clone();
            let plan = selection.mode == Mode::Plan;
            Arc::new(move |title: String, arguments: String| {
                if plan {
                    return false;
                }
                let id = current
                    .lock()
                    .ok()
                    .and_then(|c| c.clone())
                    .unwrap_or_else(|| format!("meh-approval-{}", uuid::Uuid::new_v4()));
                turn.request_permission(
                    render::permission_card(&id, &title, None, &arguments, None),
                    None,
                )
                .allowed()
            })
        };
        let _approval_scope = session.approval.enter(nested_approval)?;
        let session::Engine {
            adapter,
            conversation,
            ..
        } = &mut *engine;
        let (_, adapter) = adapter.as_ref().expect("prepared above");
        let mut io = AcpIo {
            turn,
            cwd: &session.cwd,
            mode: selection.mode,
            grants: &session.grants,
            started: HashMap::new(),
            open: Vec::new(),
            current,
            paragraph_break: None,
        };
        let result = conversation.run_turn(
            adapter.adapter(),
            &selection.model,
            &text,
            Some(&cancel),
            &mut io,
        );
        conversation.engine.set_cancel_flag(None);
        let cancelled = turn.is_cancelled() || matches!(result, Err(MehError::Interrupted));
        for id in std::mem::take(&mut io.open) {
            turn.send(render::tool_closed(&id, cancelled));
        }
        if result.is_ok() && runs_meh_loop(selection.provider.kind) {
            if let Some(size) =
                self.models
                    .context_window(&self.config, &selection.provider.id, &selection.model)
            {
                turn.send(SessionUpdate::UsageUpdate(UsageUpdate::new(
                    conversation.last_context_tokens.min(size),
                    size,
                )));
            }
        }
        drop(io);
        self.persist(session, &engine);
        match result {
            Ok(_) => Ok(StopReason::EndTurn),
            Err(_) if cancelled => Ok(StopReason::Cancelled),
            Err(error) => Err(error.into()),
        }
    }

    /// Tell the user once about MCP servers that could not be started.
    fn report_failures(&self, engine: &mut session::Engine, turn: &PromptTurn) {
        let failures = std::mem::take(&mut engine.unreported_failures);
        if failures.is_empty() {
            return;
        }
        if self.client().notices {
            for (server, error) in failures {
                turn.send(SessionUpdate::Notice(
                    Notice::new(
                        NoticeSeverity::Warning,
                        format!("MCP server `{server}` is unavailable"),
                    )
                    .description(error),
                ));
            }
        } else {
            let mut text = String::new();
            for (server, error) in failures {
                text.push_str(&format!(
                    "> ⚠️ MCP server `{server}` could not be started: {error}\n"
                ));
            }
            text.push('\n');
            turn.message_chunk(&text);
        }
    }
}

impl meh_protocol::acp::Backend for AcpHost {
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::new()
            .load_session(true)
            .prompt_capabilities(PromptCapabilities::new().embedded_context(true))
            .mcp_capabilities(McpCapabilities::new().http(true))
            .session_capabilities(
                SessionCapabilities::new()
                    .additional_directories(SessionAdditionalDirectoriesCapabilities::new())
                    .list(SessionListCapabilities::new())
                    .resume(SessionResumeCapabilities::new())
                    .close(SessionCloseCapabilities::new())
                    .system_prompt(SessionSystemPromptCapabilities::new()),
            )
    }

    fn initialize(&self, request: &InitializeRequest) {
        if let Ok(mut client) = self.client.lock() {
            client.name = request.client_info.as_ref().map(client_name);
            client.notices = request
                .client_capabilities
                .session
                .as_ref()
                .is_some_and(|s| s.notices.is_some());
        }
        // Warm the model catalog so `session/new` does not wait for providers.
        let models = self.models.clone();
        let config = self.config.clone();
        std::thread::spawn(move || {
            models.entries(&config);
        });
    }

    fn new_session(&self, request: NewSessionRequest) -> anyhow::Result<SessionSetup> {
        let client_instructions = system_prompt_text(request.system_prompt)?;
        let (cwd, additional_roots, client_servers) = workspace(
            request.cwd,
            request.additional_directories,
            request.mcp_servers,
        )?;
        let session = self.open(SessionSpec {
            id: uuid::Uuid::new_v4().to_string(),
            cwd,
            additional_roots,
            client_servers,
            selection: self.initial_selection()?,
            client: Some(self.client_label()),
            client_instructions,
            created_at: now(),
            title: None,
            history: Vec::new(),
            todos: Vec::new(),
        })?;
        if let Ok(engine) = session.engine.lock() {
            self.persist(&session, &engine);
        }
        Ok(self.setup(&session))
    }

    fn load_session(
        &self,
        request: LoadSessionRequest,
    ) -> anyhow::Result<(SessionSetup, Vec<SessionUpdate>)> {
        let session = self.reopen(
            &request.session_id.to_string(),
            request.cwd,
            request.additional_directories,
            request.mcp_servers,
            request.system_prompt,
        )?;
        let mut replay = Vec::new();
        if let Ok(engine) = session.engine.lock() {
            replay = render::replay(&engine.conversation.history, &session.cwd);
            let todos = engine.conversation.engine.todos();
            if !todos.is_empty() {
                replay.push(render::plan(todos));
            }
        }
        Ok((self.setup(&session), replay))
    }

    fn resume_session(&self, request: ResumeSessionRequest) -> anyhow::Result<SessionSetup> {
        let session = self.reopen(
            &request.session_id.to_string(),
            request.cwd,
            request.additional_directories,
            request.mcp_servers,
            request.system_prompt,
        )?;
        Ok(self.setup(&session))
    }

    fn list_sessions(&self, request: ListSessionsRequest) -> anyhow::Result<ListSessionsResponse> {
        let cwd = request.cwd.map(|cwd| cwd.canonicalize().unwrap_or(cwd));
        let sessions = self
            .store
            .list(cwd.as_deref())
            .into_iter()
            // Sessions that never received a prompt have no title and nothing to resume.
            .filter(|header| header.title.is_some())
            .map(|header| {
                SessionInfo::new(header.id, header.cwd)
                    .additional_directories(header.additional_roots)
                    .title(header.title)
                    .updated_at(iso8601(header.updated_at))
            })
            .collect();
        Ok(ListSessionsResponse::new(sessions))
    }

    fn close_session(&self, session_id: &str) -> anyhow::Result<()> {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(session_id);
        }
        Ok(())
    }

    fn set_session_mode(&self, request: SetSessionModeRequest) -> anyhow::Result<()> {
        let mode = Mode::parse(&request.mode_id.to_string())
            .ok_or_else(|| anyhow::anyhow!("unknown mode `{}`", request.mode_id))?;
        let session = self.session(&request.session_id.to_string())?;
        session
            .selection
            .lock()
            .map_err(|_| anyhow::anyhow!("session is unavailable"))?
            .mode = mode;
        self.persist_if_idle(&session);
        Ok(())
    }

    fn set_session_config_option(
        &self,
        request: SetSessionConfigOptionRequest,
    ) -> anyhow::Result<Vec<SessionConfigOption>> {
        let config_id = request.config_id.to_string();
        let value = request
            .value
            .as_value_id()
            .ok_or_else(|| anyhow::anyhow!("config option '{config_id}' expects a string value"))?
            .to_string();
        let session = self.session(&request.session_id.to_string())?;
        let mut selection = session
            .selection
            .lock()
            .map_err(|_| anyhow::anyhow!("session is unavailable"))?;
        match config_id.as_str() {
            "effort" => {
                selection.effort = meh_core::ReasoningEffort::parse(&value)
                    .ok_or_else(|| anyhow::anyhow!("invalid effort level '{value}'"))?;
            }
            "model" => {
                let enabled: Vec<&str> = self
                    .config
                    .providers
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| p.id.as_str())
                    .collect();
                let resolved =
                    meh_core::ModelRef::resolve(&value, &enabled, Some(&selection.provider.id))
                        .ok_or_else(|| anyhow::anyhow!("invalid model selection '{value}'"))?;
                // Only a selection: the adapter is rebuilt by the next prompt and the
                // conversation carries over.
                selection.provider =
                    self.enabled_provider(&resolved.provider_id)
                        .ok_or_else(|| {
                            anyhow::anyhow!("provider '{}' is unavailable", resolved.provider_id)
                        })?;
                selection.model = resolved.model_id;
            }
            other => anyhow::bail!("unsupported session config option '{other}'"),
        }
        let snapshot = selection.clone();
        drop(selection);
        self.persist_if_idle(&session);
        Ok(self.config_options(&snapshot))
    }

    fn prompt(&self, request: PromptRequest, turn: PromptTurn) -> anyhow::Result<StopReason> {
        let session = self.session(&request.session_id.to_string())?;
        let (instructions, text) =
            render::split_client_instructions(&render::prompt_text(request.prompt));
        std::thread::scope(|scope| {
            scope
                .spawn(|| self.run_prompt(&session, instructions, text, &turn))
                .join()
                .map_err(|_| anyhow::anyhow!("turn worker failed"))?
        })
    }
}

/// What a running tool call needs for its card and diff.
struct Started {
    name: String,
    args: serde_json::Value,
    /// File and its text before a write or edit (`None`: not diffable).
    before: Option<(PathBuf, Option<String>)>,
}

/// [`TurnIo`] for an ACP turn: streams to the client and asks it for approvals.
struct AcpIo<'a> {
    turn: &'a PromptTurn,
    cwd: &'a Path,
    mode: Mode,
    grants: &'a Mutex<HashSet<String>>,
    started: HashMap<String, Started>,
    /// Tool cards not closed yet.
    open: Vec<String>,
    /// The running tool call, shared with the nested-agent approval callback.
    current: Arc<Mutex<Option<String>>>,
    /// Answer text was sent, then a tool ran: the next text starts a new paragraph.
    paragraph_break: Option<bool>,
}

impl AcpIo<'_> {
    fn set_current(&self, id: Option<&str>) {
        if let Ok(mut current) = self.current.lock() {
            *current = id.map(str::to_string);
        }
    }
}

impl TurnIo for AcpIo<'_> {
    fn event(&mut self, event: TurnEvent<'_>) {
        match event {
            TurnEvent::Text(text) => {
                // Clients that do not split messages at tool calls would glue the text before
                // and after them together. A whitespace-only chunk is dropped by those that do.
                if self.paragraph_break == Some(true) {
                    self.turn.message_chunk("\n\n");
                }
                self.paragraph_break = Some(false);
                self.turn.message_chunk(text);
            }
            TurnEvent::Reasoning(text) => self.turn.thought_chunk(text),
            TurnEvent::ToolStarted {
                id,
                name,
                arguments,
            } => {
                let args: serde_json::Value =
                    serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::json!({}));
                let before = matches!(name, "write_file" | "edit_file")
                    .then(|| args.get("path").and_then(|p| p.as_str()))
                    .flatten()
                    .and_then(|path| {
                        let path = render::absolute(self.cwd, path);
                        let text = render::snapshot(&path)?;
                        Some((path, text))
                    });
                self.set_current(Some(id));
                if self.paragraph_break.is_some() {
                    self.paragraph_break = Some(true);
                }
                // The checklist is shown as the session plan instead of a card.
                if name != "todo_write" {
                    self.turn
                        .send(render::tool_started(id, name, &args, self.cwd));
                    self.open.push(id.to_string());
                }
                self.started.insert(
                    id.to_string(),
                    Started {
                        name: name.to_string(),
                        args,
                        before,
                    },
                );
            }
            TurnEvent::ToolFinished {
                id,
                output,
                is_error,
            } => {
                self.set_current(None);
                self.open.retain(|open| open != id);
                let Some(started) = self.started.get(id) else {
                    self.turn
                        .send(render::tool_finished(id, "", output, is_error, None));
                    return;
                };
                if started.name == "todo_write" {
                    if !is_error {
                        if let Ok(todos) = meh_orchestrator::tools::parse_todos(&started.args) {
                            self.turn.send(render::plan(&todos));
                        }
                    }
                    return;
                }
                let diff = if is_error {
                    None
                } else {
                    started.before.as_ref().and_then(|(path, before)| {
                        let after = std::fs::read_to_string(path).ok()?;
                        Some(Diff::new(path.clone(), after).old_text(before.clone()))
                    })
                };
                self.turn.send(render::tool_finished(
                    id,
                    &started.name,
                    output,
                    is_error,
                    diff,
                ));
            }
        }
    }

    fn approve(&mut self, request: ApprovalRequest<'_>) -> bool {
        if self.mode == Mode::Plan {
            return false;
        }
        let current = self.current.lock().ok().and_then(|c| c.clone());
        let id = request
            .call_id
            .map(str::to_string)
            .or(current)
            .unwrap_or_else(|| format!("meh-approval-{}", uuid::Uuid::new_v4()));
        let started = self.started.get(&id);
        let tool = started.map_or(request.title, |s| s.name.as_str());
        let grant = grant_for(tool);
        if let Some((key, _)) = &grant {
            if self.grants.lock().is_ok_and(|g| g.contains(key)) {
                return true;
            }
        }
        // Remote and MCP approvals already carry a descriptive title.
        let title = match started {
            Some(s)
                if matches!(
                    s.name.as_str(),
                    "write_file" | "edit_file" | "shell" | "manage_shell" | "spawn_subagent"
                ) =>
            {
                render::tool_title(&s.name, &s.args)
            }
            _ => request.title.to_string(),
        };
        let diff = started.and_then(|s| render::proposed_diff(&s.name, &s.args, self.cwd));
        let card = render::permission_card(
            &id,
            &title,
            started.map(|s| s.name.as_str()),
            request.arguments,
            diff,
        );
        let approval = self
            .turn
            .request_permission(card, grant.as_ref().map(|(_, label)| label.as_str()));
        if approval == Approval::Always {
            if let (Some((key, _)), Ok(mut grants)) = (grant, self.grants.lock()) {
                grants.insert(key);
            }
        }
        approval.allowed()
    }
}

pub fn acp_self_test_in_process(
    config: AppConfig,
) -> anyhow::Result<meh_protocol::acp::AcpHandshakeReport> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(meh_protocol::acp::self_test_in_process(Arc::new(
            AcpHost::new(config),
        )))
}

pub fn serve_acp(config: AppConfig) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(meh_protocol::acp::serve_stdio(Arc::new(AcpHost::new(
        config,
    ))))?;
    Ok(())
}
