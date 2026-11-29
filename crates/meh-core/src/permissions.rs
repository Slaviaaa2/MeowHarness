use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// High-level tool permission mode selected on the Standard tab of `/permissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Read-only workspace tools are allowed; edits, shell, and external tools prompt for approval.
    #[default]
    #[serde(alias = "ask_me", alias = "ask-me")]
    Ask,
    /// Workspace reads and file edits are auto-approved; shell and external tools prompt for approval.
    #[serde(alias = "auto_edit", alias = "auto-edit", alias = "auto-approve")]
    AutoApprove,
    /// All built-in, external MCP, and ACP tool operations are automatically approved.
    #[serde(alias = "full_auto", alias = "full-auto", alias = "full-access")]
    FullAccess,
}

impl PermissionMode {
    pub const ALL: [Self; 3] = [Self::Ask, Self::AutoApprove, Self::FullAccess];

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoApprove => "auto_approve",
            Self::FullAccess => "full_access",
        }
    }

    pub fn cli_name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoApprove => "auto-approve",
            Self::FullAccess => "full-access",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Ask => "Ask Me",
            Self::AutoApprove => "Auto Approve",
            Self::FullAccess => "Full Access",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Ask => {
                "Allow read-only workspace inspection; ask before editing files, running shell commands, or invoking external tools."
            }
            Self::AutoApprove => {
                "Auto-approve workspace reads and file edits; still ask before running shell commands or external MCP/ACP tools."
            }
            Self::FullAccess => {
                "Auto-approve all workspace tools, shell commands, external MCP tools, and ACP tool requests."
            }
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Ask => "Read: Allow · Edit: Ask · Shell: Ask · MCP/ACP: Ask",
            Self::AutoApprove => "Read: Allow · Edit: Allow · Shell: Ask · MCP/ACP: Ask",
            Self::FullAccess => "Read: Allow · Edit: Allow · Shell: Allow · MCP/ACP: Allow",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ask" | "ask-me" | "ask_me" => Some(Self::Ask),
            "auto-approve" | "auto_approve" | "auto-edit" | "auto_edit" => Some(Self::AutoApprove),
            "full-access" | "full_access" | "full-auto" | "full_auto" => Some(Self::FullAccess),
            _ => None,
        }
    }

    pub fn base_decision(self, access: ToolAccess) -> PermissionDecision {
        match (self, access) {
            (Self::Ask, ToolAccess::Read) => PermissionDecision::Allow,
            (Self::Ask, ToolAccess::Edit | ToolAccess::Shell) => PermissionDecision::Ask,
            (Self::AutoApprove, ToolAccess::Read | ToolAccess::Edit) => PermissionDecision::Allow,
            (Self::AutoApprove, ToolAccess::Shell) => PermissionDecision::Ask,
            (Self::FullAccess, _) => PermissionDecision::Allow,
        }
    }
}

/// Coarse access class for a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAccess {
    Read,
    Edit,
    Shell,
}

/// Effective runtime decision for a single tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Ask,
    Deny,
}

impl PermissionDecision {
    pub fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Ask => "Ask",
            Self::Deny => "Deny",
        }
    }
}

/// Per-tool override layered on top of the selected base `PermissionMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermissionOverride {
    #[default]
    Inherit,
    Allow,
    Ask,
    Deny,
}

impl ToolPermissionOverride {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit",
            Self::Allow => "Allow",
            Self::Ask => "Ask",
            Self::Deny => "Deny",
        }
    }

    pub fn cycle_next(self) -> Self {
        match self {
            Self::Inherit => Self::Allow,
            Self::Allow => Self::Ask,
            Self::Ask => Self::Deny,
            Self::Deny => Self::Inherit,
        }
    }

    pub fn cycle_prev(self) -> Self {
        match self {
            Self::Inherit => Self::Deny,
            Self::Allow => Self::Inherit,
            Self::Ask => Self::Allow,
            Self::Deny => Self::Ask,
        }
    }

    pub fn resolve(self, base: PermissionDecision) -> PermissionDecision {
        match self {
            Self::Inherit => base,
            Self::Allow => PermissionDecision::Allow,
            Self::Ask => PermissionDecision::Ask,
            Self::Deny => PermissionDecision::Deny,
        }
    }
}

/// Metadata for each individually configurable tool shown in `/permissions` Advanced tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedToolSpec {
    pub key: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub base_access: ToolAccess,
}

pub const MANAGED_TOOLS: &[ManagedToolSpec] = &[
    ManagedToolSpec {
        key: "read_file",
        display_name: "read_file",
        description: "Read files inside the workspace",
        base_access: ToolAccess::Read,
    },
    ManagedToolSpec {
        key: "glob",
        display_name: "glob",
        description: "List workspace files by glob pattern",
        base_access: ToolAccess::Read,
    },
    ManagedToolSpec {
        key: "grep",
        display_name: "grep",
        description: "Search file contents in the workspace",
        base_access: ToolAccess::Read,
    },
    ManagedToolSpec {
        key: "web_search",
        display_name: "web_search",
        description: "Search the web via RustXNG/Tavily/Brave/Exa/SearXNG/DuckDuckGo",
        base_access: ToolAccess::Read,
    },
    ManagedToolSpec {
        key: "write_file",
        display_name: "write_file",
        description: "Create or overwrite files in the workspace",
        base_access: ToolAccess::Edit,
    },
    ManagedToolSpec {
        key: "edit_file",
        display_name: "edit_file",
        description: "Apply targeted edits to workspace files",
        base_access: ToolAccess::Edit,
    },
    ManagedToolSpec {
        key: "shell",
        display_name: "shell",
        description: "Execute shell commands in the workspace",
        base_access: ToolAccess::Shell,
    },
    ManagedToolSpec {
        key: "mcp",
        display_name: "mcp (External MCP)",
        description: "Invoke tools exposed by connected MCP servers",
        base_access: ToolAccess::Shell,
    },
    ManagedToolSpec {
        key: "acp",
        display_name: "acp (ACP Agents)",
        description: "Respond to tool permission requests from ACP agents",
        base_access: ToolAccess::Shell,
    },
    ManagedToolSpec {
        key: "update_ui_style",
        display_name: "update_ui_style",
        description: "Change Meow Harness TUI theme & layout style",
        base_access: ToolAccess::Read,
    },
    ManagedToolSpec {
        key: "manage_shell",
        display_name: "manage_shell",
        description: "Send stdin to or kill background shells (list/status are read-only)",
        base_access: ToolAccess::Shell,
    },
    ManagedToolSpec {
        key: "spawn_subagent",
        display_name: "spawn_subagent",
        description:
            "Launch & cancel cross-provider background subagents (list/status are read-only)",
        base_access: ToolAccess::Shell,
    },
    ManagedToolSpec {
        key: "remote_exec",
        display_name: "remote_exec (SSH Remotes)",
        description:
            "Run commands on registered SSH/VPS remotes (per-remote ReadOnly/Ask/Allow still applies)",
        base_access: ToolAccess::Shell,
    },
];

/// Complete permission policy combining a Standard base mode with Advanced per-tool overrides.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PermissionPolicy {
    #[serde(default)]
    pub mode: PermissionMode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_overrides: BTreeMap<String, ToolPermissionOverride>,
    #[serde(default, skip_serializing_if = "is_inherit")]
    pub external_tools: ToolPermissionOverride,
    #[serde(default, skip_serializing_if = "is_inherit")]
    pub acp_tools: ToolPermissionOverride,
}

fn is_inherit(value: &ToolPermissionOverride) -> bool {
    *value == ToolPermissionOverride::Inherit
}

impl PermissionPolicy {
    pub fn from_mode(mode: PermissionMode) -> Self {
        Self {
            mode,
            tool_overrides: BTreeMap::new(),
            external_tools: ToolPermissionOverride::Inherit,
            acp_tools: ToolPermissionOverride::Inherit,
        }
    }

    /// Legacy read-only `plan` compatibility: allows reads and denies edits, shell, MCP, and ACP.
    pub fn read_only_plan() -> Self {
        let mut tool_overrides = BTreeMap::new();
        tool_overrides.insert("write_file".into(), ToolPermissionOverride::Deny);
        tool_overrides.insert("edit_file".into(), ToolPermissionOverride::Deny);
        tool_overrides.insert("shell".into(), ToolPermissionOverride::Deny);
        tool_overrides.insert("manage_shell".into(), ToolPermissionOverride::Deny);
        tool_overrides.insert("spawn_subagent".into(), ToolPermissionOverride::Deny);
        tool_overrides.insert("remote_exec".into(), ToolPermissionOverride::Deny);
        Self {
            mode: PermissionMode::Ask,
            tool_overrides,
            external_tools: ToolPermissionOverride::Deny,
            acp_tools: ToolPermissionOverride::Deny,
        }
    }

    /// Parse a permission mode string, including legacy `"plan"`, `"auto_edit"`, and `"full_auto"`.
    pub fn from_mode_str(raw: &str) -> Option<Self> {
        if raw.trim().eq_ignore_ascii_case("plan") {
            return Some(Self::read_only_plan());
        }
        PermissionMode::parse(raw).map(Self::from_mode)
    }

    pub fn base_decision_for_key(mode: PermissionMode, key: &str) -> PermissionDecision {
        let access = MANAGED_TOOLS
            .iter()
            .find(|tool| tool.key == key)
            .map(|tool| tool.base_access)
            .unwrap_or(ToolAccess::Shell);
        mode.base_decision(access)
    }

    pub fn override_for_key(&self, key: &str) -> ToolPermissionOverride {
        match key {
            "mcp" => self.external_tools,
            "acp" => self.acp_tools,
            other => self
                .tool_overrides
                .get(other)
                .copied()
                .unwrap_or(ToolPermissionOverride::Inherit),
        }
    }

    pub fn set_override_for_key(&mut self, key: &str, value: ToolPermissionOverride) {
        match key {
            "mcp" => self.external_tools = value,
            "acp" => self.acp_tools = value,
            other => {
                if value == ToolPermissionOverride::Inherit {
                    self.tool_overrides.remove(other);
                } else {
                    self.tool_overrides.insert(other.to_string(), value);
                }
            }
        }
    }

    pub fn clear_overrides(&mut self) {
        self.tool_overrides.clear();
        self.external_tools = ToolPermissionOverride::Inherit;
        self.acp_tools = ToolPermissionOverride::Inherit;
    }

    pub fn override_count(&self) -> usize {
        self.tool_overrides
            .values()
            .filter(|&&v| v != ToolPermissionOverride::Inherit)
            .count()
            + usize::from(self.external_tools != ToolPermissionOverride::Inherit)
            + usize::from(self.acp_tools != ToolPermissionOverride::Inherit)
    }

    pub fn decision_for_tool(&self, name: &str) -> Option<PermissionDecision> {
        let access = match name {
            "read_file" | "glob" | "grep" | "web_search" | "update_ui_style" | "remote_list" => {
                ToolAccess::Read
            }
            "write_file" | "edit_file" => ToolAccess::Edit,
            "shell" | "manage_shell" | "spawn_subagent" | "remote_exec" => ToolAccess::Shell,
            _ => return None,
        };
        let base = self.mode.base_decision(access);
        Some(self.override_for_key(name).resolve(base))
    }

    pub fn decision_for_key(&self, key: &str) -> PermissionDecision {
        let base = Self::base_decision_for_key(self.mode, key);
        self.override_for_key(key).resolve(base)
    }

    pub fn external_decision(&self) -> PermissionDecision {
        self.external_tools
            .resolve(self.mode.base_decision(ToolAccess::Shell))
    }

    pub fn acp_decision(&self) -> PermissionDecision {
        self.acp_tools
            .resolve(self.mode.base_decision(ToolAccess::Shell))
    }

    pub fn display_badge(&self) -> String {
        let overrides = self.override_count();
        if overrides == 0 {
            self.mode.display_name().to_string()
        } else {
            format!("{} +{overrides}", self.mode.display_name())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_legacy_modes() {
        assert_eq!(PermissionMode::parse("ask"), Some(PermissionMode::Ask));
        assert_eq!(PermissionMode::parse("Ask-Me"), Some(PermissionMode::Ask));
        assert_eq!(
            PermissionMode::parse("auto-approve"),
            Some(PermissionMode::AutoApprove)
        );
        assert_eq!(
            PermissionMode::parse("auto_edit"),
            Some(PermissionMode::AutoApprove)
        );
        assert_eq!(
            PermissionMode::parse("full-access"),
            Some(PermissionMode::FullAccess)
        );
        assert_eq!(
            PermissionMode::parse("full_auto"),
            Some(PermissionMode::FullAccess)
        );
        assert_eq!(PermissionMode::parse("bogus"), None);

        let plan = PermissionPolicy::from_mode_str("plan").unwrap();
        assert_eq!(
            plan.decision_for_tool("read_file"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            plan.decision_for_tool("write_file"),
            Some(PermissionDecision::Deny)
        );
        assert_eq!(
            plan.decision_for_tool("shell"),
            Some(PermissionDecision::Deny)
        );
        assert_eq!(plan.external_decision(), PermissionDecision::Deny);
        assert_eq!(plan.acp_decision(), PermissionDecision::Deny);
    }

    #[test]
    fn overrides_layer_over_base_mode_and_reset_cleanly() {
        let mut policy = PermissionPolicy::from_mode(PermissionMode::AutoApprove);
        assert_eq!(
            policy.decision_for_tool("write_file"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            policy.decision_for_tool("shell"),
            Some(PermissionDecision::Ask)
        );

        policy.set_override_for_key("shell", ToolPermissionOverride::Allow);
        policy.set_override_for_key("write_file", ToolPermissionOverride::Ask);
        policy.set_override_for_key("mcp", ToolPermissionOverride::Deny);
        assert_eq!(
            policy.decision_for_tool("shell"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            policy.decision_for_tool("write_file"),
            Some(PermissionDecision::Ask)
        );
        assert_eq!(policy.external_decision(), PermissionDecision::Deny);
        assert_eq!(policy.override_count(), 3);
        assert_eq!(policy.display_badge(), "Auto Approve +3");

        policy.clear_overrides();
        assert_eq!(policy.override_count(), 0);
        assert_eq!(policy.display_badge(), "Auto Approve");
        assert_eq!(
            policy.decision_for_tool("shell"),
            Some(PermissionDecision::Ask)
        );
    }

    #[test]
    fn update_ui_style_is_a_managed_read_tool_allowed_by_default() {
        let spec = MANAGED_TOOLS
            .iter()
            .find(|tool| tool.key == "update_ui_style")
            .expect("update_ui_style must be a managed tool");
        assert_eq!(spec.base_access, ToolAccess::Read);
        let mut policy = PermissionPolicy::from_mode(PermissionMode::Ask);
        assert_eq!(
            policy.decision_for_tool("update_ui_style"),
            Some(PermissionDecision::Allow)
        );
        policy.set_override_for_key("update_ui_style", ToolPermissionOverride::Ask);
        assert_eq!(
            policy.decision_for_tool("update_ui_style"),
            Some(PermissionDecision::Ask)
        );
    }

    #[test]
    fn background_task_tools_are_managed_shell_tools_appended_last() {
        let keys: Vec<_> = MANAGED_TOOLS.iter().map(|tool| tool.key).collect();
        assert_eq!(
            &keys[keys.len() - 3..],
            &["manage_shell", "spawn_subagent", "remote_exec"]
        );
        for key in ["manage_shell", "spawn_subagent", "remote_exec"] {
            let spec = MANAGED_TOOLS.iter().find(|tool| tool.key == key).unwrap();
            assert_eq!(spec.base_access, ToolAccess::Shell);
            for (mode, expected) in [
                (PermissionMode::Ask, PermissionDecision::Ask),
                (PermissionMode::AutoApprove, PermissionDecision::Ask),
                (PermissionMode::FullAccess, PermissionDecision::Allow),
            ] {
                assert_eq!(
                    PermissionPolicy::from_mode(mode).decision_for_tool(key),
                    Some(expected),
                    "{key} {mode:?}"
                );
            }
        }
    }

    #[test]
    fn remote_exec_is_last_managed_shell_tool_and_denied_in_plan() {
        let last = MANAGED_TOOLS.last().unwrap();
        assert_eq!(last.key, "remote_exec");
        assert_eq!(last.base_access, ToolAccess::Shell);
        // Existing indices stay stable for persisted `/permissions` cursors.
        assert_eq!(MANAGED_TOOLS[0].key, "read_file");
        assert_eq!(MANAGED_TOOLS[11].key, "spawn_subagent");
        let plan = PermissionPolicy::read_only_plan();
        assert_eq!(
            plan.decision_for_tool("remote_exec"),
            Some(PermissionDecision::Deny)
        );
        assert_eq!(
            plan.decision_for_tool("remote_list"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            PermissionPolicy::from_mode(PermissionMode::FullAccess)
                .decision_for_tool("remote_exec"),
            Some(PermissionDecision::Allow)
        );
    }

    #[test]
    fn web_search_is_a_managed_read_tool() {
        let spec = MANAGED_TOOLS
            .iter()
            .find(|tool| tool.key == "web_search")
            .expect("web_search must be a managed tool");
        assert_eq!(spec.base_access, ToolAccess::Read);
        assert_eq!(spec.display_name, "web_search");
        assert_eq!(
            PermissionPolicy::base_decision_for_key(PermissionMode::Ask, "web_search"),
            PermissionDecision::Allow
        );
    }

    #[test]
    fn web_search_decision_matches_read_file_in_every_mode() {
        for mode in PermissionMode::ALL {
            let policy = PermissionPolicy::from_mode(mode);
            let read_file = policy.decision_for_tool("read_file");
            assert_eq!(
                policy.decision_for_tool("web_search"),
                read_file,
                "{mode:?}: decision_for_tool must know web_search"
            );
            assert_eq!(
                policy.decision_for_tool("web_search"),
                Some(policy.decision_for_key("web_search")),
                "{mode:?}"
            );
            assert_eq!(
                read_file,
                Some(PermissionDecision::Allow),
                "{mode:?}: reads are allowed in every standard mode"
            );
        }
        let plan = PermissionPolicy::read_only_plan();
        assert_eq!(
            plan.decision_for_tool("web_search"),
            Some(PermissionDecision::Allow),
            "plan mode only restricts edit, shell, MCP and ACP"
        );
    }

    #[test]
    fn web_search_tool_overrides_apply_on_top_of_read_access() {
        // Ask mode inherits Allow for reads, so each override must visibly change the decision.
        let mut policy = PermissionPolicy::from_mode(PermissionMode::Ask);
        assert_eq!(
            policy.decision_for_tool("web_search"),
            Some(PermissionDecision::Allow)
        );

        for (override_value, expected) in [
            (ToolPermissionOverride::Deny, PermissionDecision::Deny),
            (ToolPermissionOverride::Ask, PermissionDecision::Ask),
            (ToolPermissionOverride::Allow, PermissionDecision::Allow),
        ] {
            policy.set_override_for_key("web_search", override_value);
            assert_eq!(policy.tool_overrides["web_search"], override_value);
            assert_eq!(
                policy.decision_for_tool("web_search"),
                Some(expected),
                "{override_value:?}"
            );
            assert_eq!(policy.decision_for_key("web_search"), expected);
        }

        policy.set_override_for_key("web_search", ToolPermissionOverride::Inherit);
        assert!(!policy.tool_overrides.contains_key("web_search"));
        assert_eq!(
            policy.decision_for_tool("web_search"),
            Some(PermissionDecision::Allow)
        );
    }
}
