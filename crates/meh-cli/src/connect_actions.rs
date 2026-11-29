//! Runtime side of the TUI `/connect` hub: snapshot building and connector mutations.
//!
//! Every function takes explicit global/project paths so it can be tested in temporary
//! directories. Text handed back to the TUI is stripped of control characters and obvious
//! credentials (URL user info and queries, secret-looking arguments); env values are never read.

use crate::connect_commands::display_command;
use anyhow::{bail, Context, Result};
use meh_config::{settings::ProviderChange, AppConfig};
use meh_core::{
    mcp_connector, ProviderKind, RemoteAccessMode, RemoteHostConfig, MCP_CONNECTOR_CATALOG,
};
use meh_protocol::{
    mcp::{self, ServerConfig},
    mcp_client::Tool,
    mcp_presets,
};
use meh_tui::{
    dashboard::DashboardAction, ConnectAcpAgent, ConnectAcpBridge, ConnectAcpClientStatus,
    ConnectMcpServer, ConnectMcpTarget, ConnectScope, ConnectSection, ConnectSnapshot,
    ConnectTestResult,
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const INSTALL_TAIL: usize = 8 * 1024;
/// Characters of install output quoted in a failure notice.
const INSTALL_ERROR_TAIL: usize = 600;
const ALLOW_WARNING: &str =
    "Warning: Allow lets remote_exec run commands on this host without asking when the global permission is Full Access.";

/// Serializes `mcp.json` read-modify-write between the dashboard loop and install workers.
static MCP_WRITE: Mutex<()> = Mutex::new(());

/// Replace control characters so untrusted config or process output cannot drive the terminal.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Drop user info, query and fragment from every URL embedded in `text`.
fn redact_urls(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|token| {
            let Some(scheme_end) = token.find("://").map(|i| i + 3) else {
                return token.to_string();
            };
            let body = token.trim_end();
            let trailing = &token[body.len()..];
            let (scheme, rest) = body.split_at(scheme_end.min(body.len()));
            let rest = rest.split(['?', '#']).next().unwrap_or_default();
            let authority_end = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(authority_end);
            let host = authority.rsplit('@').next().unwrap_or_default();
            format!("{scheme}{host}{path}{trailing}")
        })
        .collect()
}

/// Error or process text made safe to show in the TUI.
pub(crate) fn safe_text(text: &str) -> String {
    clean(&redact_urls(text).replace('\n', " "))
}

fn sensitive(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "CREDENTIAL",
        "AUTH",
        "HEADER",
    ]
    .iter()
    .any(|word| name.contains(word))
}

/// Copy-pasteable launch preview with secret-looking argument values masked.
fn command_preview(command: &str, args: &[String]) -> String {
    let mut mask_next = false;
    let args: Vec<String> = args
        .iter()
        .map(|arg| {
            if std::mem::take(&mut mask_next) {
                return "***".to_string();
            }
            // URLs first: their user info must go even when the argument also contains '='.
            let arg = redact_urls(arg);
            if let Some((key, _)) = arg.split_once('=').filter(|(key, _)| sensitive(key)) {
                return format!("{}=***", clean(key));
            }
            if !arg.contains("://") {
                if let Some((key, _)) = arg.split_once(':').filter(|(key, _)| sensitive(key)) {
                    return format!("{}:***", clean(key));
                }
            }
            mask_next = arg.starts_with('-') && sensitive(&arg);
            clean(&arg)
        })
        .collect();
    let command = clean(&redact_urls(command));
    display_command(std::iter::once(command.as_str()).chain(args.iter().map(String::as_str)))
}

fn preview(server: &ServerConfig) -> String {
    match server {
        ServerConfig::Stdio { command, args, .. } => command_preview(command, args),
        other => clean(&mcp_presets::server_config_preview(other)),
    }
}

fn mcp_path(global_dir: &Path, cwd: &Path, scope: ConnectScope) -> PathBuf {
    match scope {
        ConnectScope::Global => global_dir.join("mcp.json"),
        ConnectScope::Project => cwd.join(".meh/mcp.json"),
    }
}

/// Parse failures of either `mcp.json`, which a snapshot would otherwise silently omit.
pub(crate) fn mcp_load_errors(global_dir: &Path, cwd: &Path) -> Vec<String> {
    [ConnectScope::Global, ConnectScope::Project]
        .into_iter()
        .filter_map(|scope| {
            mcp::load_servers(&[mcp_path(global_dir, cwd, scope)])
                .err()
                .map(|e| safe_text(&e.to_string()))
        })
        .collect()
}

/// Everything the connector hub displays. `live` is `None` when connection state is unknown.
pub(crate) fn build_snapshot(
    global_dir: &Path,
    cwd: &Path,
    config: &AppConfig,
    live: Option<&[Tool]>,
) -> ConnectSnapshot {
    let load = |scope| {
        mcp::load_servers(&[mcp_path(global_dir, cwd, scope)])
            .unwrap_or_else(|_| Default::default())
    };
    let global = load(ConnectScope::Global);
    // Running from the home directory makes both scopes the same file; list it once.
    let project = if mcp_path(global_dir, cwd, ConnectScope::Project)
        == mcp_path(global_dir, cwd, ConnectScope::Global)
    {
        Default::default()
    } else {
        load(ConnectScope::Project)
    };
    let entry = |name: &String, server: &ServerConfig, scope, live: Option<&[Tool]>| {
        let prefix = format!("MCP {name} / ");
        let tool_count = live.map_or(0, |tools| {
            tools
                .iter()
                .filter(|t| t.description.starts_with(&prefix))
                .count()
        });
        ConnectMcpServer {
            name: clean(name),
            scope,
            transport: match server {
                ServerConfig::Stdio { .. } => "stdio",
                _ => "http",
            }
            .into(),
            summary: preview(server),
            connected: live.map(|_| tool_count > 0),
            tool_count,
            preset_id: mcp_connector(name)
                .filter(|p| p.id == name)
                .map(|p| p.id.to_string()),
        }
    };
    let mut mcp_servers: Vec<_> = global
        .iter()
        .map(|(name, server)| {
            // A project entry of the same name overrides this one, so it is not the live one.
            let live = live.filter(|_| !project.contains_key(name));
            entry(name, server, ConnectScope::Global, live)
        })
        .collect();
    mcp_servers.extend(
        project
            .iter()
            .map(|(name, server)| entry(name, server, ConnectScope::Project, live)),
    );
    let mut runtimes: Vec<&str> = MCP_CONNECTOR_CATALOG
        .iter()
        .flat_map(|p| p.required_runtimes.iter().chain(p.optional_apps.iter()))
        .copied()
        .collect();
    runtimes.sort_unstable();
    runtimes.dedup();
    let binary = meh_protocol::acp::preferred_meh_binary();
    let snippets = meh_protocol::acp::acp_client_snippets(&binary);
    let clients = meh_protocol::acp::AcpClientTarget::ALL
        .iter()
        .filter_map(|&target| {
            let path = target.default_settings_path()?;
            let status = meh_protocol::acp::inspect_acp_client_config(target, &path);
            Some(ConnectAcpClientStatus {
                id: target.id().to_string(),
                display_name: target.display_name().to_string(),
                settings_path: clean(&status.settings_path.display().to_string()),
                configured: status.configured,
                configured_command: status.configured_command.map(|c| clean(&c)),
            })
        })
        .collect();
    ConnectSnapshot {
        mcp_servers,
        runtimes: runtimes
            .into_iter()
            .map(|r| {
                (
                    r.to_string(),
                    meh_config::connect::detect_runtime(r).is_some(),
                )
            })
            .collect(),
        project_available: cwd.is_dir(),
        acp_bridge: ConnectAcpBridge {
            binary_path: binary.display().to_string(),
            t3_code_snippet: snippets.t3_code,
            zed_snippet: snippets.zed,
            opencode_snippet: snippets.opencode,
            generic_snippet: snippets.generic,
            clients,
        },
        acp_agents: config
            .providers
            .iter()
            .filter(|p| p.kind == ProviderKind::AcpAgent)
            .map(|p| ConnectAcpAgent {
                id: clean(&p.id),
                display_name: clean(&p.display_name),
                command: clean(p.command.as_deref().unwrap_or_default()),
                args: p.args.iter().map(|a| clean(a)).collect(),
                enabled: p.enabled,
            })
            .collect(),
        remotes: config.remotes.clone(),
    }
}

fn save_mcp(path: &Path, name: &str, server: &ServerConfig) -> Result<()> {
    let _lock = MCP_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    mcp::save_server(path, name, server)
}

/// Write a catalog preset into the chosen `mcp.json`.
pub(crate) fn add_preset(
    global_dir: &Path,
    cwd: &Path,
    preset_id: &str,
    scope: ConnectScope,
    url: Option<&str>,
) -> Result<String> {
    let preset = mcp_connector(preset_id).context("unknown MCP preset")?;
    let server = mcp_presets::build_preset_server_config(preset.id, cwd, url)?;
    let path = mcp_path(global_dir, cwd, scope);
    save_mcp(&path, preset.id, &server)?;
    Ok(format!(
        "Saved MCP preset '{}' to {}. Launch: {}",
        preset.id,
        path.display(),
        preview(&server)
    ))
}

/// Run the preset's prerequisite install, then save it. Only for user-confirmed installs.
pub(crate) fn install_and_add_preset(
    global_dir: &Path,
    cwd: &Path,
    preset_id: &str,
    scope: ConnectScope,
    url: Option<&str>,
) -> Result<String> {
    // Reject a bad preset or URL before anything is installed.
    mcp_presets::build_preset_server_config(preset_id, cwd, url)?;
    run_preset_install(preset_id)?;
    let saved = add_preset(global_dir, cwd, preset_id, scope, url)?;
    Ok(format!("Install finished. {saved}"))
}

/// Write a user-defined server into the chosen `mcp.json`.
pub(crate) fn add_custom(
    global_dir: &Path,
    cwd: &Path,
    name: &str,
    scope: ConnectScope,
    target: &ConnectMcpTarget,
) -> Result<String> {
    let server = match target {
        ConnectMcpTarget::Stdio { command, args } => ServerConfig::Stdio {
            command: command.clone(),
            args: args.clone(),
            env: Default::default(),
        },
        ConnectMcpTarget::Http { url } => ServerConfig::Http { url: url.clone() },
    };
    let path = mcp_path(global_dir, cwd, scope);
    save_mcp(&path, name, &server)?;
    Ok(format!(
        "Saved MCP server '{name}' to {}. Launch: {}",
        path.display(),
        preview(&server)
    ))
}

pub(crate) fn remove_mcp(
    global_dir: &Path,
    cwd: &Path,
    name: &str,
    scope: ConnectScope,
) -> Result<String> {
    let path = mcp_path(global_dir, cwd, scope);
    let _lock = MCP_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if !mcp::remove_server(&path, name)? {
        bail!("MCP server '{name}' not found in {}", path.display());
    }
    Ok(format!(
        "Removed MCP server '{name}' from {}",
        path.display()
    ))
}

pub(crate) fn install_acp_client(client: &str, remove: bool) -> Result<String> {
    let target = meh_protocol::acp::AcpClientTarget::parse(client)
        .context("unknown ACP client (expected `t3-code`, `zed`, or `opencode`)")?;
    let settings_path = target
        .default_settings_path()
        .context("could not determine default settings.json path for this client")?;
    if remove {
        if meh_protocol::acp::remove_acp_client_config(target, &settings_path)? {
            Ok(format!(
                "Removed Meow Harness from {} ({}). Restart {} to apply.",
                target.display_name(),
                settings_path.display(),
                target.display_name()
            ))
        } else {
            bail!(
                "Meow Harness was not configured in {} ({}).",
                target.display_name(),
                settings_path.display()
            );
        }
    } else {
        let binary = meh_protocol::acp::preferred_meh_binary();
        let outcome =
            meh_protocol::acp::install_acp_client_config(target, &settings_path, &binary)?;
        let verb = if outcome.updated {
            "Updated"
        } else {
            "Configured"
        };
        let backup = outcome
            .backup_path
            .as_ref()
            .map(|p| format!(" (backup: {})", p.display()))
            .unwrap_or_default();
        Ok(format!(
            "{verb} {} in {}{backup}. Restart {} to use Meow Harness.",
            target.display_name(),
            outcome.settings_path.display(),
            target.display_name()
        ))
    }
}

pub(crate) fn add_acp_agent(
    global_config_path: &Path,
    id: &str,
    command: &str,
    args: &[String],
) -> Result<String> {
    meh_config::add_acp_agent_in_file(global_config_path, id, id, command, args)?;
    Ok(format!(
        "Added ACP agent '{id}' to {}. Launch: {}",
        global_config_path.display(),
        command_preview(command, args)
    ))
}

/// Remove an outbound ACP agent. Refuses to delete any other kind of provider.
pub(crate) fn remove_acp_agent(
    global_config_path: &Path,
    cwd: &Path,
    id: &str,
    config: &AppConfig,
) -> Result<String> {
    let kind_of = |config: &AppConfig| config.providers.iter().find(|p| p.id == id).map(|p| p.kind);
    match kind_of(config) {
        Some(ProviderKind::AcpAgent) => {}
        Some(_) => bail!("provider '{}' is not an ACP agent", clean(id)),
        None => bail!("ACP agent '{}' not found", clean(id)),
    }
    // Removal touches both files, so neither may hold a different provider under this id.
    for path in [
        global_config_path.to_path_buf(),
        cwd.join(".meh/config.toml"),
    ] {
        let file = AppConfig::load_merged_from_file(&path, None)?;
        if kind_of(&file).is_some_and(|kind| kind != ProviderKind::AcpAgent) {
            bail!(
                "{} defines '{}' as a non-ACP provider; not removing it",
                path.display(),
                clean(id)
            );
        }
    }
    meh_config::settings::apply_provider_change(
        global_config_path,
        Some(cwd),
        &ProviderChange::Remove { id: id.into() },
    )?;
    Ok(format!(
        "Removed ACP agent '{id}' (global config {})",
        global_config_path.display()
    ))
}

pub(crate) fn add_remote(global_config_path: &Path, remote: &RemoteHostConfig) -> Result<String> {
    meh_config::upsert_remote_in_file(global_config_path, remote)?;
    let mut message = format!(
        "Saved remote '{}' ({}) [{}] to {}.",
        remote.id,
        remote.display_target(),
        remote.access_mode.label(),
        global_config_path.display()
    );
    if remote.access_mode == RemoteAccessMode::Allow {
        message.push(' ');
        message.push_str(ALLOW_WARNING);
    }
    Ok(message)
}

/// Remove a remote from both the global and the project config.
pub(crate) fn remove_remote(global_config_path: &Path, cwd: &Path, id: &str) -> Result<String> {
    let global = meh_config::remove_remote_in_file(global_config_path, id)?;
    let project_path = cwd.join(".meh/config.toml");
    let project = meh_config::remove_remote_in_file(&project_path, id)?;
    if !global && !project {
        bail!("remote '{}' not found", clean(id));
    }
    let mut paths = Vec::new();
    if global {
        paths.push(global_config_path.display().to_string());
    }
    if project {
        paths.push(project_path.display().to_string());
    }
    Ok(format!(
        "Removed remote '{id}' from {}",
        paths.join(" and ")
    ))
}

pub(crate) fn set_remote_mode(
    global_config_path: &Path,
    id: &str,
    mode: RemoteAccessMode,
) -> Result<String> {
    meh_config::set_remote_access_mode_in_file(global_config_path, id, mode)?;
    let mut message = format!(
        "Set remote '{id}' to {} in {}.",
        mode.label(),
        global_config_path.display()
    );
    if mode == RemoteAccessMode::Allow {
        message.push(' ');
        message.push_str(ALLOW_WARNING);
    }
    Ok(message)
}

/// Outcome of a `config.toml` connector change.
pub(crate) struct ConfigChange {
    pub ok: bool,
    pub message: String,
    /// Configuration the session must adopt; `None` when nothing changed.
    pub updated: Option<AppConfig>,
}

/// Apply an ACP agent or remote action to the files and reload the merged configuration.
pub(crate) fn change_config(
    global_dir: &Path,
    cwd: &Path,
    config: &AppConfig,
    action: &DashboardAction,
) -> ConfigChange {
    let path = global_dir.join("config.toml");
    // The remote whose effective access mode must match what was requested.
    let mut remote = None;
    let result = match action {
        DashboardAction::ConnectAddAcpAgent { id, command, args } => {
            add_acp_agent(&path, id, command, args)
        }
        DashboardAction::ConnectRemoveAcpAgent { id } => remove_acp_agent(&path, cwd, id, config),
        DashboardAction::ConnectAddRemote(r) => {
            remote = Some((r.id.as_str(), Some(r.access_mode)));
            add_remote(&path, r)
        }
        DashboardAction::ConnectRemoveRemote { id } => {
            remote = Some((id.as_str(), None));
            remove_remote(&path, cwd, id)
        }
        DashboardAction::ConnectSetRemoteMode { id, mode } => {
            remote = Some((id.as_str(), Some(*mode)));
            set_remote_mode(&path, id, *mode)
        }
        _ => Err(anyhow::anyhow!("unsupported connector change")),
    };
    let message = match result {
        Ok(message) => message,
        Err(error) => {
            return ConfigChange {
                ok: false,
                message: safe_text(&error.to_string()),
                updated: None,
            }
        }
    };
    match AppConfig::load_merged_from_file(&path, Some(cwd)) {
        Ok(updated) => {
            let overridden = remote.and_then(|(id, mode)| {
                let effective = updated.remotes.iter().find(|r| r.id == id)?;
                (Some(effective.access_mode) != mode).then(|| effective.access_mode.label())
            });
            ConfigChange {
                ok: overridden.is_none(),
                message: match overridden {
                    Some(mode) => format!(
                        "{message} However, the project .meh/config.toml overrides it: effective mode is {mode}."
                    ),
                    None => message,
                },
                updated: Some(updated),
            }
        }
        Err(error) => ConfigChange {
            ok: false,
            message: format!(
                "{message} Reloading the configuration failed: {}",
                safe_text(&error.to_string())
            ),
            // Fail closed: a remote that changed is unusable until the config loads again.
            updated: remote.map(|(id, _)| {
                let mut updated = config.clone();
                updated.remotes.retain(|r| r.id != id);
                updated
            }),
        },
    }
}

fn kill_tree(child: &mut std::process::Child) {
    // The child leads its own process group, so this also stops its descendants.
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `args` without a shell, returning the last [`INSTALL_TAIL`] bytes of its output.
fn run_bounded(args: &[String], directory: Option<&Path>, timeout: Duration) -> Result<String> {
    let (program, rest) = args.split_first().context("empty install command")?;
    let mut command = Command::new(program);
    command
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .with_context(|| format!("could not start '{program}'"))?;
    let tail = Arc::new(Mutex::new(Vec::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as _),
        child.stderr.take().map(|s| Box::new(s) as _),
    ];
    for mut stream in streams.into_iter().flatten() {
        let tail = tail.clone();
        let done = done_tx.clone();
        thread::spawn(move || {
            let _done = done;
            let mut buffer = [0; 4096];
            while let Ok(read @ 1..) = stream.read(&mut buffer) {
                if let Ok(mut tail) = tail.lock() {
                    tail.extend_from_slice(&buffer[..read]);
                    let excess = tail.len().saturating_sub(INSTALL_TAIL);
                    tail.drain(..excess);
                }
            }
        });
    }
    drop(done_tx);
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            kill_tree(&mut child);
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };
    // Descendants may keep the pipes open, so wait only briefly for the readers.
    let _ = done_rx.recv_timeout(Duration::from_secs(2));
    let output = tail
        .lock()
        .map(|tail| String::from_utf8_lossy(&tail).into_owned())
        .unwrap_or_default();
    match status {
        Some(status) if status.success() => Ok(output),
        Some(status) => {
            let skip = output.chars().count().saturating_sub(INSTALL_ERROR_TAIL);
            let end: String = output.chars().skip(skip).collect();
            bail!("install failed ({status}): {}", safe_text(end.trim()))
        }
        None => bail!("install timed out after {}s", timeout.as_secs()),
    }
}

/// Run a catalog preset's fixed install command. Callers must have the user's confirmation.
fn run_preset_install(preset_id: &str) -> Result<String> {
    let args = mcp_presets::preset_install_command(preset_id)
        .context("no install command for this preset")?;
    // Run outside the project so a checkout cannot substitute its own package binaries.
    let neutral = meh_config::global_meh_dir()
        .parent()
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf);
    run_bounded(&args, neutral.as_deref(), INSTALL_TIMEOUT)
}

/// Plain-text listing of the requested hub section(s) for the timeline.
pub(crate) fn summary_text(snapshot: &ConnectSnapshot, section: ConnectSection) -> String {
    let wants = |wanted| section == ConnectSection::All || section == wanted;
    let mut blocks = Vec::new();
    if wants(ConnectSection::Mcp) {
        let mut lines = vec!["Tools (MCP)".to_string()];
        if snapshot.mcp_servers.is_empty() {
            lines.push("  (no MCP servers configured)".into());
        }
        for server in &snapshot.mcp_servers {
            let state = match server.connected {
                Some(true) => format!("connected, {} tools", server.tool_count),
                Some(false) => "not connected".into(),
                None => "status unknown".into(),
            };
            lines.push(format!(
                "  {} [{}] {} {} — {state}",
                server.name,
                server.scope.label(),
                server.transport,
                server.summary
            ));
        }
        let available: Vec<_> = MCP_CONNECTOR_CATALOG
            .iter()
            .filter(|p| {
                !snapshot
                    .mcp_servers
                    .iter()
                    .any(|s| s.preset_id.as_deref() == Some(p.id))
            })
            .map(|p| p.id)
            .collect();
        if !available.is_empty() {
            lines.push(format!("  available presets: {}", available.join(", ")));
        }
        let runtimes: Vec<_> = snapshot
            .runtimes
            .iter()
            .map(|(name, found)| format!("{name} {}", if *found { "✓" } else { "✗" }))
            .collect();
        lines.push(format!("  runtimes: {}", runtimes.join(", ")));
        blocks.push(lines.join("\n"));
    }
    if wants(ConnectSection::Acp) {
        let bridge = &snapshot.acp_bridge;
        let mut lines = vec![
            "ACP (T3 Code)".to_string(),
            format!("  bridge: {} --acp", clean(&bridge.binary_path)),
        ];
        for client in &bridge.clients {
            lines.push(format!(
                "  client {} — {} ({})",
                client.display_name,
                if client.configured {
                    "✓ configured"
                } else {
                    "not configured"
                },
                clean(&client.settings_path)
            ));
        }
        lines.push("  auto-configure: /connect acp install t3-code (or zed, opencode)".into());
        lines.push(format!("T3 Code:\n{}", bridge.t3_code_snippet));
        lines.push(format!("Zed:\n{}", bridge.zed_snippet));
        lines.push(format!("OpenCode:\n{}", bridge.opencode_snippet));
        lines.push(
            "  Add OpenCode as an ACP agent: /connect → ACP → add agent (id `opencode`, command `opencode acp`)"
                .into(),
        );
        if snapshot.acp_agents.is_empty() {
            lines.push("  (no outbound ACP agents)".into());
        }
        for agent in &snapshot.acp_agents {
            lines.push(format!(
                "  agent {} — {}{}",
                agent.id,
                command_preview(&agent.command, &agent.args),
                if agent.enabled { "" } else { " (disabled)" }
            ));
        }
        blocks.push(lines.join("\n"));
    }
    if wants(ConnectSection::Remotes) {
        let mut lines = vec!["Remotes (VPS)".to_string()];
        if snapshot.remotes.is_empty() {
            lines.push("  (no remotes registered)".into());
        }
        for remote in &snapshot.remotes {
            lines.push(format!(
                "  {} {} [{}]{}",
                clean(&remote.id),
                clean(&remote.display_target()),
                remote.access_mode.label(),
                if remote.enabled { "" } else { " (disabled)" }
            ));
        }
        blocks.push(lines.join("\n"));
    }
    blocks.join("\n\n")
}

pub(crate) fn remote_test_result(result: &meh_orchestrator::RemoteTestResult) -> ConnectTestResult {
    let mut message = safe_text(&result.message);
    if let Some(hint) = &result.hint {
        // Hints are fixed text from the orchestrator, not remote output.
        message.push_str(" — hint: ");
        message.push_str(hint);
    }
    ConnectTestResult {
        ok: result.ok,
        message,
        elapsed_ms: Some(result.elapsed_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dirs {
        _root: tempfile::TempDir,
        global: PathBuf,
        cwd: PathBuf,
    }

    fn dirs() -> Dirs {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("global");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        Dirs {
            _root: root,
            global,
            cwd,
        }
    }

    fn load(d: &Dirs) -> AppConfig {
        AppConfig::load_merged_from_file(&d.global.join("config.toml"), Some(&d.cwd)).unwrap()
    }

    #[test]
    fn snapshot_lists_both_scopes_without_secrets() {
        let d = dirs();
        let mut env = std::collections::BTreeMap::new();
        env.insert("LOG_LEVEL".to_string(), "debug-xyz".to_string());
        mcp::save_server(
            &d.global.join("mcp.json"),
            "mine",
            &ServerConfig::Stdio {
                command: "server".into(),
                args: vec![
                    "--api-key".into(),
                    "arg-secret".into(),
                    "--token=eq-secret".into(),
                    "https://user:url-secret@host/p?q=query-secret".into(),
                ],
                env,
            },
        )
        .unwrap();
        add_preset(&d.global, &d.cwd, "playwright", ConnectScope::Project, None).unwrap();
        let tools = [Tool {
            name: "mcp_0_0".into(),
            description: "MCP playwright / navigate: go".into(),
            input_schema: serde_json::json!({}),
        }];
        let snapshot = build_snapshot(&d.global, &d.cwd, &load(&d), Some(&tools));
        assert_eq!(snapshot.mcp_servers.len(), 2);
        let mine = &snapshot.mcp_servers[0];
        assert_eq!(
            (mine.name.as_str(), mine.scope, mine.preset_id.as_deref()),
            ("mine", ConnectScope::Global, None)
        );
        assert_eq!((mine.connected, mine.tool_count), (Some(false), 0));
        let preset = &snapshot.mcp_servers[1];
        assert_eq!(preset.scope, ConnectScope::Project);
        assert_eq!(preset.preset_id.as_deref(), Some("playwright"));
        assert_eq!((preset.connected, preset.tool_count), (Some(true), 1));
        assert!(snapshot.project_available);
        let text = format!(
            "{snapshot:?}{}",
            summary_text(&snapshot, ConnectSection::All)
        );
        for secret in [
            "debug-xyz",
            "arg-secret",
            "eq-secret",
            "url-secret",
            "query-secret",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        for heading in ["Tools (MCP)", "ACP (T3 Code)", "Remotes (VPS)"] {
            assert!(text.contains(heading), "{text}");
        }
        assert!(text.contains("agent_servers"), "{text}");
        let unknown = build_snapshot(&d.global, &d.cwd, &load(&d), None);
        assert!(unknown.mcp_servers.iter().all(|s| s.connected.is_none()));
        let remotes_only = summary_text(&unknown, ConnectSection::Remotes);
        assert!(!remotes_only.contains("Tools (MCP)"));
    }

    #[test]
    fn mcp_round_trip_preserves_others_and_rejects_url_credentials() {
        let d = dirs();
        let path = d.global.join("mcp.json");
        add_custom(
            &d.global,
            &d.cwd,
            "keep",
            ConnectScope::Global,
            &ConnectMcpTarget::Http {
                url: "https://example.com/mcp".into(),
            },
        )
        .unwrap();
        add_preset(&d.global, &d.cwd, "playwright", ConnectScope::Global, None).unwrap();
        remove_mcp(&d.global, &d.cwd, "playwright", ConnectScope::Global).unwrap();
        assert!(remove_mcp(&d.global, &d.cwd, "playwright", ConnectScope::Global).is_err());
        let servers = mcp::load_servers(std::slice::from_ref(&path)).unwrap();
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["keep"]);
        let before = std::fs::read(&path).unwrap();
        assert!(add_custom(
            &d.global,
            &d.cwd,
            "bad",
            ConnectScope::Global,
            &ConnectMcpTarget::Http {
                url: "https://u:p@host".into()
            },
        )
        .is_err());
        assert_eq!(before, std::fs::read(&path).unwrap());
        assert!(mcp_load_errors(&d.global, &d.cwd).is_empty());
        std::fs::write(&path, "{").unwrap();
        assert_eq!(mcp_load_errors(&d.global, &d.cwd).len(), 1);
    }

    #[test]
    fn remote_changes_round_trip_and_report_project_overrides() {
        let d = dirs();
        let path = d.global.join("config.toml");
        std::fs::write(&path, "[general]\nstartup_usage_check = false\n").unwrap();
        let remote = RemoteHostConfig::new("prod", "deploy", "example.com");
        let added = change_config(
            &d.global,
            &d.cwd,
            &load(&d),
            &DashboardAction::ConnectAddRemote(remote.clone()),
        );
        assert!(added.ok, "{}", added.message);
        assert!(added.message.contains("deploy@example.com:22"));
        let config = added.updated.unwrap();
        assert_eq!(config.remotes.len(), 1);

        let before = std::fs::read(&path).unwrap();
        let mut invalid = remote.clone();
        invalid.host = "-oProxyCommand=x".into();
        let rejected = change_config(
            &d.global,
            &d.cwd,
            &config,
            &DashboardAction::ConnectAddRemote(invalid),
        );
        assert!(!rejected.ok && rejected.updated.is_none());
        assert_eq!(before, std::fs::read(&path).unwrap());

        let allowed = change_config(
            &d.global,
            &d.cwd,
            &config,
            &DashboardAction::ConnectSetRemoteMode {
                id: "prod".into(),
                mode: RemoteAccessMode::Allow,
            },
        );
        assert!(allowed.ok && allowed.message.contains("Warning"));
        let config = allowed.updated.unwrap();
        assert_eq!(config.remotes[0].access_mode, RemoteAccessMode::Allow);

        // A project entry wins over the global one, so the user must be told.
        std::fs::create_dir_all(d.cwd.join(".meh")).unwrap();
        meh_config::upsert_remote_in_file(&d.cwd.join(".meh/config.toml"), &remote).unwrap();
        let overridden = change_config(
            &d.global,
            &d.cwd,
            &config,
            &DashboardAction::ConnectSetRemoteMode {
                id: "prod".into(),
                mode: RemoteAccessMode::ReadOnly,
            },
        );
        assert!(!overridden.ok && overridden.message.contains("effective mode is Ask"));

        let removed = change_config(
            &d.global,
            &d.cwd,
            &config,
            &DashboardAction::ConnectRemoveRemote { id: "prod".into() },
        );
        assert!(removed.ok, "{}", removed.message);
        assert!(removed.updated.unwrap().remotes.is_empty());
        assert!(!load(&d).general.startup_usage_check);
        assert!(remove_remote(&path, &d.cwd, "prod").is_err());
    }

    #[test]
    fn acp_agent_round_trip_and_other_providers_are_protected() {
        let d = dirs();
        let path = d.global.join("config.toml");
        std::fs::write(
            &path,
            "[[providers]]\nid = 'api'\ndisplay_name = 'Api'\nkind = 'open_ai_compat'\n",
        )
        .unwrap();
        add_acp_agent(&path, "helper", "helper-bin", &["--acp".into()]).unwrap();
        let config = load(&d);
        let snapshot = build_snapshot(&d.global, &d.cwd, &config, None);
        assert_eq!(snapshot.acp_agents.len(), 1);
        assert_eq!(snapshot.acp_agents[0].command, "helper-bin");

        let before = std::fs::read(&path).unwrap();
        assert!(remove_acp_agent(&path, &d.cwd, "api", &config).is_err());
        assert_eq!(before, std::fs::read(&path).unwrap());

        remove_acp_agent(&path, &d.cwd, "helper", &config).unwrap();
        let ids: Vec<_> = load(&d).providers.iter().map(|p| p.id.clone()).collect();
        assert!(ids.contains(&"api".to_string()) && !ids.contains(&"helper".to_string()));
    }

    #[test]
    fn remote_test_result_includes_hint() {
        let result = remote_test_result(&meh_orchestrator::RemoteTestResult {
            ok: false,
            elapsed_ms: 7,
            message: "Permission\u{1b}[31m denied".into(),
            hint: Some("check the SSH key".into()),
        });
        assert!(!result.ok);
        assert_eq!(result.elapsed_ms, Some(7));
        assert!(result.message.ends_with(" — hint: check the SSH key"));
        assert!(!result.message.contains('\u{1b}'));
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_caps_output_and_enforces_timeout() {
        let args = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let long = "x".repeat(INSTALL_TAIL + 100);
        let output = run_bounded(&args(&["printf", "%s", &long]), None, INSTALL_TIMEOUT).unwrap();
        assert_eq!(output.len(), INSTALL_TAIL);
        assert!(run_bounded(&args(&["false"]), None, INSTALL_TIMEOUT).is_err());
        let error = run_bounded(&args(&["sleep", "30"]), None, Duration::from_millis(100))
            .unwrap_err()
            .to_string();
        assert!(error.contains("timed out"), "{error}");
    }
}
