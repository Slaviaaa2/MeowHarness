//! One ACP session: its workspace, the client's selections (model, effort, mode), permission
//! grants, and the conversation engine that runs its turns.
use super::super::{
    acp_approval, merged_mcp_servers, to_acp_mcp_servers, Adapter, AppConfig, ConversationRunner,
};
use super::store::SessionRecord;
use agent_client_protocol::v1::schema::{SessionMode, SessionModeState};
use meh_core::{PermissionMode, PermissionPolicy, ProviderConfig, ProviderKind, ReasoningEffort};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// How much the agent may do without asking the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Reads run freely; edits, commands and external tools ask the client first.
    Default,
    /// Read-only investigation that ends in a plan. T3 Code switches to it by id `plan`.
    Plan,
    /// Everything runs without asking (explicit tool denials still apply).
    FullAccess,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Default, Mode::Plan, Mode::FullAccess];

    pub fn id(self) -> &'static str {
        match self {
            Mode::Default => "default",
            Mode::Plan => "plan",
            Mode::FullAccess => "full-access",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Mode::Default => "Ask",
            Mode::Plan => "Plan",
            Mode::FullAccess => "Full access",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Mode::Default => {
                "Read freely; ask before editing files, running commands or using external tools"
            }
            Mode::Plan => "Read-only: investigate and propose a plan without changing anything",
            Mode::FullAccess => "Edit files and run commands without asking",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.id() == id)
    }

    /// The mode a new session starts in, from `general.default_permission_mode`.
    pub fn from_config(config: &AppConfig) -> Self {
        let raw = config.general.default_permission_mode.trim();
        if raw.eq_ignore_ascii_case("plan") {
            Mode::Plan
        } else if PermissionMode::parse(raw) == Some(PermissionMode::FullAccess) {
            Mode::FullAccess
        } else {
            Mode::Default
        }
    }

    /// Tool policy for this mode. Per-tool overrides from the configuration are kept, so a
    /// tool the user denied stays denied in every mode.
    pub fn policy(self, config: &AppConfig) -> PermissionPolicy {
        if self == Mode::Plan {
            return PermissionPolicy::read_only_plan();
        }
        let mut policy = config.effective_permissions();
        policy.mode = match self {
            Mode::FullAccess => PermissionMode::FullAccess,
            _ => PermissionMode::Ask,
        };
        policy
    }
}

pub(super) fn mode_state(current: Mode) -> SessionModeState {
    SessionModeState::new(
        current.id(),
        Mode::ALL
            .iter()
            .map(|mode| SessionMode::new(mode.id(), mode.name()).description(mode.description()))
            .collect(),
    )
}

/// What the client selected; changing it never waits for a running turn.
#[derive(Debug, Clone)]
pub(super) struct Selection {
    pub provider: ProviderConfig,
    pub model: String,
    pub effort: ReasoningEffort,
    pub mode: Mode,
}

/// Turn-time state, locked for the whole turn.
pub(super) struct Engine {
    /// Built on the first prompt for a provider and replaced when the selection moves to
    /// another provider, so clients can browse models without starting anything.
    pub adapter: Option<(String, Adapter)>,
    pub conversation: ConversationRunner,
    /// Whether MCP servers are handed to a nested ACP agent instead of run by meh.
    pub nested: bool,
    /// MCP server failures not reported to the client yet.
    pub unreported_failures: Vec<(String, String)>,
}

pub(super) struct AcpSession {
    pub id: String,
    pub cwd: PathBuf,
    pub additional_roots: Vec<PathBuf>,
    /// MCP servers the client supplied; their tools are trusted.
    pub client_servers: BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    pub created_at: i64,
    pub selection: Mutex<Selection>,
    pub engine: Mutex<Engine>,
    /// "Always allow" answers given in this session, by grant key.
    pub grants: Mutex<HashSet<String>>,
    /// Routes a nested ACP agent's permission requests to the running turn.
    pub approval: Arc<acp_approval::SessionPermissionHandler>,
    pub title: Mutex<Option<String>>,
}

/// Inputs for building a session's engine.
pub(super) struct SessionSpec {
    pub id: String,
    pub cwd: PathBuf,
    pub additional_roots: Vec<PathBuf>,
    pub client_servers: BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    pub selection: Selection,
    pub client: Option<String>,
    pub client_instructions: Option<String>,
    pub created_at: i64,
    pub title: Option<String>,
    pub history: Vec<meh_providers::ConversationMessage>,
    pub todos: Vec<meh_orchestrator::tools::TodoItem>,
}

/// The conversation engine for `selection`'s provider: meh runs the MCP servers itself,
/// unless the provider is a nested ACP agent, which receives them instead.
fn conversation_for(
    config: &AppConfig,
    spec_cwd: &std::path::Path,
    additional_roots: &[PathBuf],
    client_servers: &BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    nested: bool,
) -> anyhow::Result<ConversationRunner> {
    let servers = if nested {
        None
    } else {
        Some(merged_mcp_servers(spec_cwd, client_servers.clone())?)
    };
    let trusted: HashSet<String> = client_servers.keys().cloned().collect();
    // There is no secret prompt in ACP; the client's own `request_secret` tool (T3 Code)
    // takes the name instead.
    ConversationRunner::new_with_trusted_mcp(
        config,
        spec_cwd,
        additional_roots,
        servers,
        trusted,
        false,
    )
}

impl AcpSession {
    /// Build a session. Must run outside the ACP runtime: MCP clients start runtimes.
    pub fn build(config: &AppConfig, spec: SessionSpec) -> anyhow::Result<Self> {
        let nested = spec.selection.provider.kind == ProviderKind::AcpAgent;
        let mut conversation = conversation_for(
            config,
            &spec.cwd,
            &spec.additional_roots,
            &spec.client_servers,
            nested,
        )?;
        conversation.client = spec.client;
        conversation.client_instructions = spec.client_instructions;
        conversation.history = spec.history;
        conversation.engine.set_todos(spec.todos);
        let unreported_failures = conversation.mcp_failures();
        Ok(Self {
            id: spec.id,
            cwd: spec.cwd,
            additional_roots: spec.additional_roots,
            client_servers: spec.client_servers,
            created_at: spec.created_at,
            selection: Mutex::new(spec.selection),
            engine: Mutex::new(Engine {
                adapter: None,
                conversation,
                nested,
                unreported_failures,
            }),
            grants: Mutex::new(HashSet::new()),
            approval: Arc::new(acp_approval::SessionPermissionHandler::new(false)),
            title: Mutex::new(spec.title),
        })
    }

    pub fn selection(&self) -> Selection {
        match self.selection.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Make `engine` ready for `selection`: rebuild the conversation when switching between
    /// meh's loop and a nested ACP agent (history carries over), and the adapter when the
    /// provider changed.
    pub fn prepare(
        &self,
        config: &AppConfig,
        engine: &mut Engine,
        selection: &Selection,
    ) -> anyhow::Result<()> {
        let nested = selection.provider.kind == ProviderKind::AcpAgent;
        if nested != engine.nested {
            let mut fresh = conversation_for(
                config,
                &self.cwd,
                &self.additional_roots,
                &self.client_servers,
                nested,
            )?;
            let old = &mut engine.conversation;
            fresh.history = std::mem::take(&mut old.history);
            fresh.client = old.client.take();
            fresh.client_instructions = old.client_instructions.take();
            fresh.engine.set_todos(old.engine.todos().to_vec());
            engine.unreported_failures.extend(fresh.mcp_failures());
            engine.conversation = fresh;
            engine.nested = nested;
            engine.adapter = None;
        }
        if engine
            .adapter
            .as_ref()
            .is_none_or(|(id, _)| *id != selection.provider.id)
        {
            let servers = if nested {
                Some(to_acp_mcp_servers(merged_mcp_servers(
                    &self.cwd,
                    self.client_servers.clone(),
                )?))
            } else {
                None
            };
            let adapter = Adapter::new_with_permissions_at(
                selection.provider.clone(),
                self.approval.clone(),
                &self.cwd,
                servers,
                &self.additional_roots,
            )?;
            engine.adapter = Some((selection.provider.id.clone(), adapter));
        }
        let (_, adapter) = engine.adapter.as_ref().expect("adapter was just built");
        adapter.adapter().set_effort(selection.effort);
        let conversation = &mut engine.conversation;
        conversation.effort = selection.effort;
        conversation.plan_mode = selection.mode == Mode::Plan;
        conversation
            .engine
            .set_policy(selection.mode.policy(config));
        Ok(())
    }

    /// Add instructions the client sent with a prompt; repeats are ignored.
    pub fn add_client_instructions(engine: &mut Engine, instructions: &str) {
        let conversation = &mut engine.conversation;
        match &mut conversation.client_instructions {
            Some(existing) if existing.contains(instructions) => {}
            Some(existing) => {
                existing.push_str("\n\n");
                existing.push_str(instructions);
            }
            None => conversation.client_instructions = Some(instructions.to_string()),
        }
    }

    pub fn record(&self, engine: &Engine, updated_at: i64) -> SessionRecord {
        let selection = self.selection();
        let conversation = &engine.conversation;
        SessionRecord {
            version: SessionRecord::version(),
            id: self.id.clone(),
            cwd: self.cwd.clone(),
            additional_roots: self.additional_roots.clone(),
            title: self.title.lock().ok().and_then(|t| t.clone()),
            created_at: self.created_at,
            updated_at,
            provider_id: selection.provider.id,
            model: selection.model,
            effort: selection.effort.canonical_name().to_string(),
            mode: selection.mode.id().to_string(),
            client_instructions: conversation.client_instructions.clone(),
            todos: conversation.engine.todos().to_vec(),
            history: conversation.history.clone(),
        }
    }
}

/// What "always allow" covers for a tool, and how the option describes it. Tools whose
/// every use must be confirmed (remote commands) have none.
pub(super) fn grant_for(tool: &str) -> Option<(String, String)> {
    match tool {
        "write_file" | "edit_file" => Some(("edit".into(), "file edits".into())),
        "shell" | "manage_shell" => Some(("shell".into(), "shell commands".into())),
        "spawn_subagent" => Some(("subagent".into(), "subagents".into())),
        "remote_exec" | "remote_list" => None,
        "" => None,
        other => Some((format!("tool:{other}"), format!("`{other}`"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_map_to_policies_and_keep_denials() {
        let mut config = AppConfig::default();
        config.general.default_permission_mode = "full_access".into();
        assert_eq!(Mode::from_config(&config), Mode::FullAccess);
        config.general.default_permission_mode = "plan".into();
        assert_eq!(Mode::from_config(&config), Mode::Plan);
        config.general.default_permission_mode = "ask".into();
        assert_eq!(Mode::from_config(&config), Mode::Default);
        let mut policy = config.effective_permissions();
        policy.set_override_for_key("shell", meh_core::ToolPermissionOverride::Deny);
        config.set_permissions(policy);
        let full = Mode::FullAccess.policy(&config);
        assert_eq!(
            full.decision_for_tool("edit_file"),
            Some(meh_core::PermissionDecision::Allow)
        );
        assert_eq!(
            full.decision_for_tool("shell"),
            Some(meh_core::PermissionDecision::Deny)
        );
        assert_eq!(
            Mode::Default.policy(&config).decision_for_tool("edit_file"),
            Some(meh_core::PermissionDecision::Ask)
        );
        assert_eq!(
            Mode::Plan.policy(&config).decision_for_tool("write_file"),
            Some(meh_core::PermissionDecision::Deny)
        );
        let state = mode_state(Mode::Plan);
        assert_eq!(state.current_mode_id.to_string(), "plan");
        assert_eq!(state.available_modes.len(), 3);
    }

    #[test]
    fn grants_group_related_tools() {
        assert_eq!(grant_for("edit_file").unwrap().0, "edit");
        assert_eq!(grant_for("write_file").unwrap().0, "edit");
        assert_eq!(grant_for("manage_shell").unwrap().0, "shell");
        assert!(grant_for("remote_exec").is_none());
        assert_eq!(grant_for("delegate_task").unwrap().0, "tool:delegate_task");
    }
}
