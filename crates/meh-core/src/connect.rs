//! Pure connector-hub domain types for `/connect` and `meh connect`.
//!
//! Contains SSH/VPS remote host definitions with strict anti-injection validation and the
//! curated MCP connector catalog metadata. No I/O happens here.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

/// Per-remote guardrail applied on top of the global `remote_exec` permission decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAccessMode {
    /// Only commands passing the conservative read-only guard may run (still approval-gated
    /// by the global policy).
    #[serde(alias = "read-only", alias = "readonly")]
    ReadOnly,
    /// Every command requires interactive approval, even under global `FullAccess`.
    #[default]
    Ask,
    /// Commands follow the global `remote_exec` permission decision.
    Allow,
}

impl RemoteAccessMode {
    /// All modes in cycle order (`Ask` → `ReadOnly` → `Allow`).
    pub const ALL: [Self; 3] = [Self::Ask, Self::ReadOnly, Self::Allow];

    /// Parse user input (`ask`, `read-only`, `read_only`, `readonly`, `allow`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "read-only" | "read_only" | "readonly" | "ro" => Some(Self::ReadOnly),
            "allow" => Some(Self::Allow),
            _ => None,
        }
    }

    /// Short badge label shown in the TUI and CLI.
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "ReadOnly",
            Self::Ask => "Ask",
            Self::Allow => "Allow",
        }
    }

    /// Kebab-case name used by `meh connect remote add --mode`.
    pub fn cli_name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Ask => "ask",
            Self::Allow => "allow",
        }
    }

    /// Human-readable explanation of the guardrail.
    pub fn description(self) -> &'static str {
        match self {
            Self::ReadOnly => {
                "Only inspection commands pass; redirections, chaining, and write/destructive utilities are rejected."
            }
            Self::Ask => "Every remote command asks for approval, even under Full Access.",
            Self::Allow => {
                "Remote commands follow the global remote_exec permission (may auto-run under Full Access)."
            }
        }
    }

    /// Next mode in the `Ask` → `ReadOnly` → `Allow` → `Ask` cycle.
    pub fn cycle_next(self) -> Self {
        match self {
            Self::Ask => Self::ReadOnly,
            Self::ReadOnly => Self::Allow,
            Self::Allow => Self::Ask,
        }
    }
}

fn default_port() -> u16 {
    22
}
fn default_true() -> bool {
    true
}
fn default_connect_timeout() -> u64 {
    10
}

/// Default SSH port.
pub const DEFAULT_REMOTE_PORT: u16 = 22;
/// Inclusive bounds for `connect_timeout_secs`.
pub const REMOTE_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=60;

/// A registered SSH/VPS remote reachable by the permission-gated `remote_exec` tool.
///
/// Never contains passwords or passphrases; authentication relies on SSH keys/agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHostConfig {
    pub id: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub access_mode: RemoteAccessMode,
    #[serde(default = "default_true")]
    pub strict_host_key_checking: bool,
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl RemoteHostConfig {
    /// Construct a remote with secure defaults (port 22, `Ask`, strict host keys, 10s timeout).
    pub fn new(id: impl Into<String>, user: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            host: host.into(),
            port: DEFAULT_REMOTE_PORT,
            user: user.into(),
            identity_file: None,
            working_dir: None,
            access_mode: RemoteAccessMode::Ask,
            strict_host_key_checking: true,
            connect_timeout_secs: default_connect_timeout(),
            enabled: true,
            description: None,
        }
    }

    /// `user@host` destination passed to `ssh` after `--`.
    pub fn destination(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    /// `user@host:port` display form.
    pub fn display_target(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }

    /// Validate every field; see [`validate_remote_host_config`].
    pub fn validate(&self) -> Result<(), RemoteValidationError> {
        validate_remote_host_config(self)
    }
}

/// Parse a `user@host` target string into `(user, host)` with validation.
pub fn parse_remote_target(target: &str) -> Result<(String, String), RemoteValidationError> {
    let (user, host) = target
        .split_once('@')
        .ok_or_else(|| RemoteValidationError::InvalidTarget(target.to_string()))?;
    validate_remote_user(user)?;
    validate_remote_host(host)?;
    Ok((user.to_string(), host.to_string()))
}

/// Validation failures for remote definitions. Messages never include secrets.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RemoteValidationError {
    #[error(
        "invalid remote id '{0}': use 1-64 letters, digits, '-', '_' or '.', not starting with '-'"
    )]
    InvalidId(String),
    #[error("invalid remote host '{0}': use a hostname, IPv4, or IPv6 address without spaces, shell metacharacters, or a leading '-'")]
    InvalidHost(String),
    #[error(
        "invalid remote user '{0}': use letters, digits, '-', '_' or '.', not starting with '-'"
    )]
    InvalidUser(String),
    #[error("invalid remote target '{0}': expected user@host")]
    InvalidTarget(String),
    #[error("invalid remote port: must be 1-65535")]
    InvalidPort,
    #[error("invalid connect_timeout_secs {0}: must be between 1 and 60")]
    InvalidTimeout(u64),
    #[error("invalid working_dir: must be non-empty without control characters or NUL")]
    InvalidWorkingDir,
    #[error("invalid identity_file: must be a non-empty path without control characters or a leading '-'")]
    InvalidIdentityFile,
    #[error("invalid description: must not contain control characters")]
    InvalidDescription,
}

fn has_control(raw: &str) -> bool {
    raw.chars().any(char::is_control)
}

/// Remote ids: 1–64 chars of `[A-Za-z0-9._-]`, not starting with `-` or `.`.
pub fn validate_remote_id(id: &str) -> Result<(), RemoteValidationError> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with(['-', '.'])
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(RemoteValidationError::InvalidId(sanitize_for_error(id)))
    }
}

/// Hosts: DNS names / IPv4 (`[A-Za-z0-9.-]`) or IPv6 literals (`[0-9A-Fa-f:.]`, optionally
/// bracketed), max 253 chars, never starting with `-`.
pub fn validate_remote_host(host: &str) -> Result<(), RemoteValidationError> {
    let err = || Err(RemoteValidationError::InvalidHost(sanitize_for_error(host)));
    if host.is_empty() || host.len() > 253 || host.starts_with('-') {
        return err();
    }
    let inner = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let dns = inner
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && !inner.starts_with(['-', '.'])
        && !inner.ends_with('-')
        && !inner.contains("..")
        && inner.split('.').all(|label| label.len() <= 63);
    let ipv6 = inner.contains(':')
        && inner
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'));
    if (dns && inner == host) || ipv6 {
        Ok(())
    } else {
        err()
    }
}

/// Users: 1–32 chars of `[A-Za-z0-9._-]`, not starting with `-`.
pub fn validate_remote_user(user: &str) -> Result<(), RemoteValidationError> {
    let ok = !user.is_empty()
        && user.len() <= 32
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(RemoteValidationError::InvalidUser(sanitize_for_error(user)))
    }
}

/// Validate a full remote definition: id, host, user, port ≠ 0, timeout in `1..=60`,
/// and well-formed optional fields.
pub fn validate_remote_host_config(remote: &RemoteHostConfig) -> Result<(), RemoteValidationError> {
    validate_remote_id(&remote.id)?;
    validate_remote_host(&remote.host)?;
    validate_remote_user(&remote.user)?;
    if remote.port == 0 {
        return Err(RemoteValidationError::InvalidPort);
    }
    if !REMOTE_TIMEOUT_RANGE.contains(&remote.connect_timeout_secs) {
        return Err(RemoteValidationError::InvalidTimeout(
            remote.connect_timeout_secs,
        ));
    }
    if remote
        .working_dir
        .as_deref()
        .is_some_and(|dir| dir.trim().is_empty() || has_control(dir))
    {
        return Err(RemoteValidationError::InvalidWorkingDir);
    }
    if let Some(identity) = &remote.identity_file {
        let raw = identity.to_string_lossy();
        if raw.trim().is_empty() || has_control(&raw) || raw.starts_with('-') {
            return Err(RemoteValidationError::InvalidIdentityFile);
        }
    }
    if remote.description.as_deref().is_some_and(has_control) {
        return Err(RemoteValidationError::InvalidDescription);
    }
    Ok(())
}

/// Keep error messages printable and bounded.
fn sanitize_for_error(raw: &str) -> String {
    raw.chars()
        .take(80)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Transport used by a curated MCP connector preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConnectorTransport {
    Stdio,
    Http,
}

impl McpConnectorTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }
}

/// Static metadata for one curated MCP connector shown by `/connect` and `meh connect mcp catalog`.
///
/// `command` + `args` describe the default stdio launch. The literal `{workspace_root}` inside
/// `args` is replaced by the builder with the chosen workspace root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpConnectorCatalogEntry {
    pub id: &'static str,
    pub display_name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub transport: McpConnectorTransport,
    pub command: &'static str,
    pub args: &'static [&'static str],
    /// Executables that must be on `PATH` (e.g. `uvx`, `npx`).
    pub required_runtimes: &'static [&'static str],
    /// Optional companion app executables that are detected but not required (e.g. `blender`).
    pub optional_apps: &'static [&'static str],
    /// Optional prerequisite install command, run only after explicit confirmation.
    pub optional_install_cmd: Option<&'static [&'static str]>,
    /// Env vars the server reads at runtime; never written to `mcp.json`.
    pub required_secret_env: &'static [&'static str],
    /// Whether the preset accepts an alternate HTTP bridge URL (`--url`).
    pub supports_custom_url: bool,
    pub setup_notes: &'static str,
}

/// Placeholder in catalog args replaced with the workspace root.
pub const WORKSPACE_ROOT_PLACEHOLDER: &str = "{workspace_root}";

/// Curated catalog of major-tool MCP connectors.
pub const MCP_CONNECTOR_CATALOG: &[McpConnectorCatalogEntry] = &[
    McpConnectorCatalogEntry {
        id: "blender",
        display_name: "Blender",
        category: "3D / DCC",
        description: "Control Blender scenes, objects, and materials via the blender-mcp addon bridge.",
        transport: McpConnectorTransport::Stdio,
        command: "uvx",
        args: &["blender-mcp"],
        required_runtimes: &["uvx"],
        optional_apps: &["blender"],
        optional_install_cmd: None,
        required_secret_env: &[],
        supports_custom_url: false,
        setup_notes: "Install the blender-mcp addon in Blender (Edit > Preferences > Add-ons) and click 'Connect to MCP server'; it listens on loopback 127.0.0.1:9876 only. Requires uv (uvx).",
    },
    McpConnectorCatalogEntry {
        id: "unity",
        display_name: "Unity",
        category: "Game Engine",
        description: "Drive the Unity Editor (scenes, assets, scripts) through MCP for Unity.",
        transport: McpConnectorTransport::Stdio,
        command: "uvx",
        args: &["--from", "mcpforunityserver", "mcp-for-unity"],
        required_runtimes: &["uvx"],
        optional_apps: &["unity", "unityhub"],
        optional_install_cmd: None,
        required_secret_env: &[],
        supports_custom_url: true,
        setup_notes: "Add the MCP for Unity package via Unity Package Manager (Add package from git URL), open Window > MCP for Unity, and start the bridge. Pass --url to use an HTTP bridge instead of stdio.",
    },
    McpConnectorCatalogEntry {
        id: "godot",
        display_name: "Godot",
        category: "Game Engine",
        description: "Launch, run, and inspect Godot projects and scenes.",
        transport: McpConnectorTransport::Stdio,
        command: "npx",
        args: &["-y", "@coding-solo/godot-mcp"],
        required_runtimes: &["npx"],
        optional_apps: &["godot", "godot4"],
        optional_install_cmd: None,
        required_secret_env: &[],
        supports_custom_url: false,
        setup_notes: "Requires Node.js (npx) and a Godot 4 executable on PATH (or set GODOT_PATH in your environment).",
    },
    McpConnectorCatalogEntry {
        id: "playwright",
        display_name: "Playwright",
        category: "Browser Automation",
        description: "Automate a real browser (navigate, click, snapshot) with Microsoft Playwright MCP.",
        transport: McpConnectorTransport::Stdio,
        command: "npx",
        args: &["-y", "@playwright/mcp@latest"],
        required_runtimes: &["npx"],
        optional_apps: &[],
        optional_install_cmd: Some(&["npx", "-y", "playwright", "install", "chromium"]),
        required_secret_env: &[],
        supports_custom_url: false,
        setup_notes: "Requires Node.js (npx). The optional install step downloads the Chromium browser used by Playwright.",
    },
    McpConnectorCatalogEntry {
        id: "figma",
        display_name: "Figma",
        category: "Design",
        description: "Read Figma files, frames, and layout data for design-to-code work.",
        transport: McpConnectorTransport::Stdio,
        command: "npx",
        args: &["-y", "figma-developer-mcp", "--stdio"],
        required_runtimes: &["npx"],
        optional_apps: &[],
        optional_install_cmd: None,
        required_secret_env: &["FIGMA_API_KEY"],
        supports_custom_url: false,
        setup_notes: "Export FIGMA_API_KEY in your environment (or store it via /secrets); the token is never written to mcp.json.",
    },
    McpConnectorCatalogEntry {
        id: "github",
        display_name: "GitHub",
        category: "Dev Platform",
        description: "Browse repositories, issues, and pull requests via the GitHub MCP server.",
        transport: McpConnectorTransport::Stdio,
        command: "npx",
        args: &["-y", "@modelcontextprotocol/server-github"],
        required_runtimes: &["npx"],
        optional_apps: &[],
        optional_install_cmd: None,
        required_secret_env: &["GITHUB_PERSONAL_ACCESS_TOKEN"],
        supports_custom_url: false,
        setup_notes: "Export GITHUB_PERSONAL_ACCESS_TOKEN (fine-grained, least privilege) in your environment or via /secrets; the token is never written to mcp.json.",
    },
    McpConnectorCatalogEntry {
        id: "context7",
        display_name: "Context7",
        category: "Docs",
        description: "Fetch up-to-date, version-specific library documentation and code examples.",
        transport: McpConnectorTransport::Stdio,
        command: "npx",
        args: &["-y", "@upstash/context7-mcp"],
        required_runtimes: &["npx"],
        optional_apps: &[],
        optional_install_cmd: None,
        required_secret_env: &[],
        supports_custom_url: false,
        setup_notes: "Requires Node.js (npx). An optional CONTEXT7_API_KEY raises rate limits; keep it in your environment.",
    },
    McpConnectorCatalogEntry {
        id: "filesystem",
        display_name: "Filesystem",
        category: "Local Files",
        description: "Sandboxed file access limited to the chosen workspace root.",
        transport: McpConnectorTransport::Stdio,
        command: "npx",
        args: &["-y", "@modelcontextprotocol/server-filesystem", WORKSPACE_ROOT_PLACEHOLDER],
        required_runtimes: &["npx"],
        optional_apps: &[],
        optional_install_cmd: None,
        required_secret_env: &[],
        supports_custom_url: false,
        setup_notes: "Access is restricted to the workspace root (override with --root). Requires Node.js (npx).",
    },
];

/// Look up a curated MCP connector by id (case-insensitive).
pub fn mcp_connector(id: &str) -> Option<&'static McpConnectorCatalogEntry> {
    let id = id.trim();
    MCP_CONNECTOR_CATALOG
        .iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(id))
}

/// How an app runs Meow Harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppLink {
    /// The app is an ACP client and starts `meh --acp` as its agent.
    Acp,
    /// The app is an MCP client and starts `meh mcp serve` as a tool server.
    Mcp,
    /// The app runs CLI agents in its own terminals and starts `meh` itself.
    Terminal,
}

impl AppLink {
    pub fn label(self) -> &'static str {
        match self {
            Self::Acp => "ACP agent",
            Self::Mcp => "MCP server",
            Self::Terminal => "terminal agent",
        }
    }

    /// Arguments the app passes to the `meh` binary.
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::Acp => &["--acp"],
            Self::Mcp => &["mcp", "serve"],
            Self::Terminal => &[],
        }
    }
}

/// An app that can use Meow Harness, each through the integration it actually supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum App {
    T3Code,
    Zed,
    JetBrains,
    OpenCode,
    Orca,
    /// Any other ACP client, configured by hand from the generic snippet.
    OtherAcp,
}

impl App {
    pub const ALL: [Self; 6] = [
        Self::T3Code,
        Self::Zed,
        Self::JetBrains,
        Self::OpenCode,
        Self::Orca,
        Self::OtherAcp,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::T3Code => "t3-code",
            Self::Zed => "zed",
            Self::JetBrains => "jetbrains",
            Self::OpenCode => "opencode",
            Self::Orca => "orca",
            Self::OtherAcp => "acp-client",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::T3Code => "T3 Code",
            Self::Zed => "Zed",
            Self::JetBrains => "JetBrains IDEs",
            Self::OpenCode => "OpenCode",
            Self::Orca => "Orca",
            Self::OtherAcp => "Other ACP client",
        }
    }

    pub fn link(self) -> AppLink {
        match self {
            Self::T3Code | Self::Zed | Self::JetBrains | Self::OtherAcp => AppLink::Acp,
            Self::OpenCode => AppLink::Mcp,
            Self::Orca => AppLink::Terminal,
        }
    }

    /// What the app gets from Meow Harness.
    pub fn summary(self) -> &'static str {
        match self {
            Self::T3Code => {
                "Meow Harness appears as a provider; every enabled provider's models are in the model picker."
            }
            Self::Zed => "Meow Harness appears as an external agent in the Agent Panel.",
            Self::JetBrains => {
                "Meow Harness appears as a custom agent in the AI Assistant agent picker."
            }
            Self::OpenCode => {
                "OpenCode calls Meow Harness tools over MCP. To drive OpenCode from meh instead, add `opencode acp` under Agents (ACP) or /login → OpenCode CLI."
            }
            Self::Orca => "Orca runs Meow Harness (the TUI) as a CLI agent in its worktree terminals.",
            Self::OtherAcp => "Any client that speaks the Agent Client Protocol can start `meh --acp`.",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "t3-code" | "t3code" | "t3" => Some(Self::T3Code),
            "zed" => Some(Self::Zed),
            "jetbrains" | "intellij" | "idea" => Some(Self::JetBrains),
            "opencode" | "open-code" => Some(Self::OpenCode),
            "orca" => Some(Self::Orca),
            "acp-client" | "acp" | "other" => Some(Self::OtherAcp),
            _ => None,
        }
    }

    /// Settings file Meow Harness registers itself in, or `None` when the app is set up by
    /// hand (see [`App::manual_steps`]).
    pub fn settings_path(self) -> Option<PathBuf> {
        let env = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home = || env("HOME").or_else(|| env("USERPROFILE"));
        let config_dir = || env("XDG_CONFIG_HOME").or_else(|| home().map(|h| h.join(".config")));
        match self {
            Self::T3Code => env("T3_HOME")
                .or_else(|| home().map(|h| h.join(".t3")))
                .map(|d| d.join("userdata").join("settings.json")),
            Self::Zed => config_dir().map(|d| d.join("zed").join("settings.json")),
            Self::JetBrains => home().map(|h| h.join(".jetbrains").join("acp.json")),
            Self::OpenCode => env("OPENCODE_CONFIG")
                .or_else(|| config_dir().map(|d| d.join("opencode").join("opencode.json"))),
            Self::Orca | Self::OtherAcp => None,
        }
    }

    /// Steps for apps that keep their agent list in their own UI.
    pub fn manual_steps(self) -> Option<&'static str> {
        match self {
            Self::Orca => Some(
                "In Orca open Settings → Agents → Add custom agent, then enter the name and command below (no arguments).",
            ),
            Self::OtherAcp => Some(
                "Register an agent server in the client's settings with the command and arguments below.",
            ),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> RemoteHostConfig {
        RemoteHostConfig::new("prod-1", "deploy", "example.com")
    }

    #[test]
    fn access_mode_parse_label_cycle_and_default() {
        assert_eq!(RemoteAccessMode::default(), RemoteAccessMode::Ask);
        assert_eq!(
            RemoteAccessMode::parse("read-only"),
            Some(RemoteAccessMode::ReadOnly)
        );
        assert_eq!(
            RemoteAccessMode::parse("READ_ONLY"),
            Some(RemoteAccessMode::ReadOnly)
        );
        assert_eq!(
            RemoteAccessMode::parse("allow"),
            Some(RemoteAccessMode::Allow)
        );
        assert_eq!(RemoteAccessMode::parse("yolo"), None);
        for mode in RemoteAccessMode::ALL {
            assert_eq!(RemoteAccessMode::parse(mode.cli_name()), Some(mode));
            assert!(!mode.description().is_empty());
        }
        assert_eq!(
            RemoteAccessMode::Ask.cycle_next(),
            RemoteAccessMode::ReadOnly
        );
        assert_eq!(RemoteAccessMode::Allow.cycle_next(), RemoteAccessMode::Ask);
        assert_eq!(RemoteAccessMode::ReadOnly.label(), "ReadOnly");
    }

    #[test]
    fn secure_defaults_apply_to_new_remote() {
        let remote = RemoteHostConfig::new("vps", "ops", "10.0.0.5");
        assert_eq!(default_port(), 22);
        assert_eq!(default_connect_timeout(), 10);
        assert_eq!(remote.port, 22);
        assert_eq!(remote.access_mode, RemoteAccessMode::Ask);
        assert!(remote.strict_host_key_checking);
        assert_eq!(remote.connect_timeout_secs, 10);
        assert!(remote.enabled);
        assert_eq!(remote.display_target(), "ops@10.0.0.5:22");
        remote.validate().unwrap();
    }

    #[test]
    fn rejects_option_injection_and_shell_metacharacters() {
        for bad in [
            "-oProxyCommand=sh",
            "a b",
            "a;b",
            "a$b",
            "a`b`",
            "",
            "a\nb",
            "x|y",
        ] {
            assert!(validate_remote_id(bad).is_err(), "id {bad:?}");
            assert!(validate_remote_user(bad).is_err(), "user {bad:?}");
            assert!(validate_remote_host(bad).is_err(), "host {bad:?}");
        }
        assert!(validate_remote_host("-oProxyCommand=touch /tmp/x").is_err());
        assert!(validate_remote_host("host..example").is_err());
        assert!(validate_remote_host("host@evil").is_err());
        assert!(validate_remote_host("[::1;rm]").is_err());
        assert!(validate_remote_host(&"a".repeat(254)).is_err());
        assert!(validate_remote_user(&"u".repeat(33)).is_err());
        assert!(validate_remote_id(&"i".repeat(65)).is_err());
    }

    #[test]
    fn accepts_hostnames_ipv4_and_ipv6() {
        for good in [
            "example.com",
            "10.0.0.1",
            "my-vps",
            "::1",
            "[2001:db8::1]",
            "fe80::1",
        ] {
            validate_remote_host(good).unwrap();
        }
        validate_remote_user("deploy_user.1").unwrap();
        validate_remote_id("prod_1.eu-west").unwrap();
    }

    #[test]
    fn rejects_bad_port_timeout_and_optional_fields() {
        let mut r = remote();
        r.port = 0;
        assert_eq!(r.validate(), Err(RemoteValidationError::InvalidPort));
        let mut r = remote();
        r.connect_timeout_secs = 0;
        assert_eq!(r.validate(), Err(RemoteValidationError::InvalidTimeout(0)));
        r.connect_timeout_secs = 61;
        assert!(r.validate().is_err());
        let mut r = remote();
        r.working_dir = Some("/srv\napp".into());
        assert_eq!(r.validate(), Err(RemoteValidationError::InvalidWorkingDir));
        let mut r = remote();
        r.identity_file = Some(PathBuf::from("-oProxyCommand=x"));
        assert_eq!(
            r.validate(),
            Err(RemoteValidationError::InvalidIdentityFile)
        );
        let mut r = remote();
        r.description = Some("bad\u{7}".into());
        assert_eq!(r.validate(), Err(RemoteValidationError::InvalidDescription));
        remote().validate().unwrap();
    }

    #[test]
    fn parses_user_at_host_targets() {
        assert_eq!(
            parse_remote_target("deploy@example.com").unwrap(),
            ("deploy".into(), "example.com".into())
        );
        assert!(parse_remote_target("example.com").is_err());
        assert!(parse_remote_target("-l@example.com").is_err());
        assert!(parse_remote_target("u@-oProxyCommand=x").is_err());
    }

    #[test]
    fn catalog_covers_curated_presets_without_inline_secrets() {
        let ids: Vec<_> = MCP_CONNECTOR_CATALOG.iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            [
                "blender",
                "unity",
                "godot",
                "playwright",
                "figma",
                "github",
                "context7",
                "filesystem"
            ]
        );
        assert_eq!(
            mcp_connector("GitHub").unwrap().required_secret_env,
            ["GITHUB_PERSONAL_ACCESS_TOKEN"]
        );
        assert!(mcp_connector("nope").is_none());
        for entry in MCP_CONNECTOR_CATALOG {
            assert!(!entry.required_runtimes.is_empty());
            assert!(entry.required_runtimes.contains(&entry.command));
            assert!(!entry.setup_notes.is_empty());
        }
        assert!(mcp_connector("filesystem")
            .unwrap()
            .args
            .contains(&WORKSPACE_ROOT_PLACEHOLDER));
    }
}
