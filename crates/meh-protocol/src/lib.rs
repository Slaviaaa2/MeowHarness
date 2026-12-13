//! ACP (`agent-client-protocol`) and MCP (`rmcp`) client/server integration descriptors.
//!
//! MCP transports use rmcp; ACP integration is still in progress.

use serde::{Deserialize, Serialize};

/// External MCP server entry parsed from `.meh/mcp.json` or `.mcp.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpServerConfig {
    Stdio {
        name: String,
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    StreamableHttp {
        name: String,
        url: String,
    },
}

/// Capabilities exposed when running `meh --acp` or `meh mcp serve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolCapabilities {
    pub acp_client: bool,
    pub acp_server: bool,
    pub mcp_client: bool,
    pub mcp_server: bool,
}

impl Default for ProtocolCapabilities {
    fn default() -> Self {
        Self {
            acp_client: false,
            acp_server: false,
            mcp_client: true,
            mcp_server: true,
        }
    }
}

pub mod mcp;

pub mod acp;

pub mod integrations;

pub use agent_client_protocol as acp_sdk;

pub mod mcp_client;

pub mod mcp_presets;
