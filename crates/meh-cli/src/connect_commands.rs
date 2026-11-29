use anyhow::{bail, Context, Result};
use clap::Subcommand;
use meh_core::{RemoteAccessMode, RemoteHostConfig, MCP_CONNECTOR_CATALOG};
use meh_protocol::{mcp, mcp_presets};
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// `meh connect` — unified connector hub (MCP tools, ACP / T3 Code, SSH remotes).
#[derive(Debug, Subcommand)]
pub enum ConnectCommand {
    /// Summarize MCP servers, presets, runtimes, the ACP bridge, ACP agents, and remotes
    List {
        #[arg(long)]
        json: bool,
    },
    /// Curated MCP connector catalog and mcp.json management
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// `meh --acp` bridge snippets (T3 Code / Zed / OpenCode) and live handshake test
    Acp {
        #[command(subcommand)]
        command: AcpCommand,
    },
    /// SSH/VPS remotes reachable by the permission-gated `remote_exec` tool
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
}
#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// List curated MCP connector presets
    Catalog,
    /// Add a curated preset to mcp.json (shows the exact command first)
    Add {
        preset: String,
        #[arg(long)]
        project: bool,
        #[arg(long)]
        install: bool,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        root: Option<PathBuf>,
    },
    #[command(group(clap::ArgGroup::new("transport").required(true).multiple(false).args(["command", "url"])))]
    /// Add a custom stdio or HTTP MCP server
    AddCustom {
        name: String,
        #[arg(long)]
        command: Option<String>,
        #[arg(long, requires = "command")]
        arg: Vec<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        project: bool,
    },
    /// Remove an MCP server from mcp.json (requires --yes)
    Remove {
        name: String,
        #[arg(long)]
        project: bool,
        #[arg(long, required = true)]
        yes: bool,
    },
}
#[derive(Debug, Subcommand)]
pub enum AcpCommand {
    /// Print ready-to-paste T3 Code / Zed / generic ACP client config for `meh --acp`
    T3Code {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        test: bool,
    },
    /// Automatically configure T3 Code, Zed, or OpenCode to use Meow Harness (creates a .bak backup)
    Install {
        /// Target ACP client (`t3-code`, `zed`, or `opencode`)
        #[arg(value_parser = ["t3-code", "zed"])]
        client: String,
        /// Override the target settings.json file path
        #[arg(long)]
        path: Option<PathBuf>,
        /// Remove the Meow Harness ACP entry instead of installing it
        #[arg(long)]
        remove: bool,
        /// Skip the interactive confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Skip the live ACP handshake test after installing
        #[arg(long)]
        no_test: bool,
    },
    /// Run a real ACP v1 `initialize` handshake against `meh --acp`
    Test {
        /// Test the in-process ACP server instead of spawning `meh --acp`
        #[arg(long)]
        in_process: bool,
    },
}
#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    /// List registered remotes
    List {
        #[arg(long)]
        json: bool,
    },
    /// Register (or replace) a remote; TARGET is user@host. Never stores passwords.
    Add {
        id: String,
        target: String,
        #[arg(long, default_value_t = 22)]
        port: u16,
        #[arg(long)]
        identity: Option<PathBuf>,
        #[arg(long)]
        working_dir: Option<String>,
        #[arg(long, default_value="ask", value_parser=["ask", "read-only", "allow"])]
        mode: String,
        #[arg(long)]
        description: Option<String>,
    },
    /// SSH BatchMode connectivity test (`echo meh-remote-ok`)
    Test { id: String },
    /// Remove a remote (requires --yes)
    Remove {
        id: String,
        #[arg(long, required = true)]
        yes: bool,
    },
}
fn config(global: &Path, cwd: &Path) -> Result<meh_config::AppConfig> {
    Ok(meh_config::AppConfig::load_merged_from_file(
        &global.join("config.toml"),
        Some(cwd),
    )?)
}
fn path(global: &Path, cwd: &Path, project: bool) -> PathBuf {
    if project {
        cwd.join(".meh/mcp.json")
    } else {
        global.join("mcp.json")
    }
}
fn handshake(
    in_process: bool,
    global: &Path,
    cwd: &Path,
) -> Result<meh_protocol::acp::AcpHandshakeReport> {
    if in_process {
        return crate::runtime::acp_self_test_in_process(config(global, cwd)?);
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(meh_protocol::acp::handshake_command(
            &exe,
            &["--acp".into()],
            Duration::from_secs(15),
        ))
}
fn report(out: &mut dyn Write, report: &meh_protocol::acp::AcpHandshakeReport) -> Result<()> {
    writeln!(
        out,
        "Protocol: {}  Agent: {} {}  MCP HTTP: {}  Elapsed: {}ms",
        report.protocol_version,
        report.agent_name.as_deref().unwrap_or("unknown"),
        report.agent_version.as_deref().unwrap_or("unknown"),
        report.mcp_http,
        report.elapsed_ms
    )?;
    Ok(())
}
/// Quote one argument for display so previews are copy-pasteable in a POSIX shell.
fn display_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@=+,%".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub(crate) fn display_command<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts
        .into_iter()
        .map(display_arg)
        .collect::<Vec<_>>()
        .join(" ")
}

fn server_preview(server: &mcp::ServerConfig) -> String {
    match server {
        mcp::ServerConfig::Stdio { command, args, .. } => display_command(
            std::iter::once(command.as_str()).chain(args.iter().map(String::as_str)),
        ),
        other => mcp_presets::server_config_preview(other),
    }
}

fn mark(found: bool) -> &'static str {
    if found {
        "✓"
    } else {
        "✗"
    }
}

/// Run `meh connect`; interactive prompts are only offered when stdin is a terminal.
pub fn run(cmd: &ConnectCommand, global: &Path, cwd: &Path, out: &mut dyn Write) -> Result<()> {
    run_with(cmd, global, cwd, out, std::io::stdin().is_terminal())
}

fn run_with(
    cmd: &ConnectCommand,
    global: &Path,
    cwd: &Path,
    out: &mut dyn Write,
    interactive: bool,
) -> Result<()> {
    match cmd {
        ConnectCommand::Mcp { command } => match command {
            McpCommand::Catalog => {
                writeln!(
                    out,
                    "MCP connector catalog (add with `meh connect mcp add <id>`):"
                )?;
                for p in MCP_CONNECTOR_CATALOG {
                    let runtimes = p
                        .required_runtimes
                        .iter()
                        .map(|r| {
                            format!(
                                "{r} {}",
                                mark(meh_config::connect::detect_runtime(r).is_some())
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    writeln!(out, "\n  {:<11} {} — {}", p.id, p.display_name, p.category)?;
                    writeln!(out, "    {}", p.description)?;
                    writeln!(
                        out,
                        "    launch:   {}",
                        display_command(std::iter::once(p.command).chain(p.args.iter().copied()))
                    )?;
                    writeln!(out, "    runtimes: {runtimes}")?;
                    if !p.required_secret_env.is_empty() {
                        writeln!(
                            out,
                            "    secrets:  {} (read from your environment; never stored in mcp.json)",
                            p.required_secret_env.join(", ")
                        )?;
                    }
                    if let Some(install) = p.optional_install_cmd {
                        writeln!(
                            out,
                            "    install:  {} (only with --install, after confirmation)",
                            display_command(install.iter().copied())
                        )?;
                    }
                }
            }
            McpCommand::Add {
                preset,
                project,
                install,
                yes,
                url,
                root,
            } => {
                let p = meh_core::mcp_connector(preset).context("unknown MCP preset")?;
                let server = mcp_presets::build_preset_server_config(
                    p.id,
                    root.as_deref().unwrap_or(cwd),
                    url.as_deref(),
                )?;
                let target = path(global, cwd, *project);
                writeln!(
                    out,
                    "Preset: {} ({})\nLaunch: {}\nTarget: {}",
                    p.display_name,
                    p.id,
                    server_preview(&server),
                    target.display()
                )?;
                for secret in p.required_secret_env {
                    writeln!(
                        out,
                        "{secret}: {} (set in environment; never stored)",
                        if std::env::var_os(secret).is_some() {
                            "set"
                        } else {
                            "missing"
                        }
                    )?;
                }
                for runtime in p.required_runtimes {
                    if meh_config::connect::detect_runtime(runtime).is_none() {
                        writeln!(out, "Warning: missing runtime {runtime}")?;
                    }
                }
                writeln!(out, "{}", p.setup_notes)?;
                if *install {
                    let args = mcp_presets::preset_install_command(p.id)
                        .context("no install command for preset")?;
                    writeln!(
                        out,
                        "Install: {}",
                        display_command(args.iter().map(String::as_str))
                    )?;
                    out.flush()?;
                    if !yes {
                        if !interactive {
                            bail!("--install requires --yes when stdin is not a terminal");
                        }
                        write!(out, "Install? [y/N] ")?;
                        out.flush()?;
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        if !line.trim().eq_ignore_ascii_case("y") {
                            bail!("installation cancelled");
                        }
                    }
                    let status = std::process::Command::new(&args[0])
                        .args(&args[1..])
                        .status()?;
                    anyhow::ensure!(status.success(), "installation failed: {status}");
                }
                mcp::save_server(&target, p.id, &server)?;
                writeln!(
                    out,
                    "Saved MCP server '{}' to {}. Restart meh or press `t` in /connect to reconnect.",
                    p.id,
                    target.display()
                )?;
            }
            McpCommand::AddCustom {
                name,
                command,
                arg,
                url,
                project,
            } => {
                let server = if let Some(command) = command {
                    mcp::ServerConfig::Stdio {
                        command: command.clone(),
                        args: arg.clone(),
                        env: Default::default(),
                    }
                } else {
                    mcp::ServerConfig::Http {
                        url: url.clone().context("URL required")?,
                    }
                };
                let target = path(global, cwd, *project);
                mcp::save_server(&target, name, &server)?;
                writeln!(
                    out,
                    "Saved MCP server '{name}' ({}) to {}",
                    server_preview(&server),
                    target.display()
                )?;
            }
            McpCommand::Remove { name, project, yes } => {
                anyhow::ensure!(*yes, "--yes required");
                let target = path(global, cwd, *project);
                if !mcp::remove_server(&target, name)? {
                    bail!("MCP server '{name}' not found in {}", target.display());
                }
                writeln!(out, "Removed MCP server '{name}' from {}", target.display())?;
            }
        },
        ConnectCommand::Acp { command } => match command {
            AcpCommand::T3Code { json, test } => {
                let exe = meh_protocol::acp::preferred_meh_binary();
                let s = meh_protocol::acp::acp_client_snippets(&exe);
                if *json {
                    let mut v = serde_json::json!({"binary":exe,"t3_code":serde_json::from_str::<serde_json::Value>(&s.t3_code)?,"zed":serde_json::from_str::<serde_json::Value>(&s.zed)?,"generic":serde_json::from_str::<serde_json::Value>(&s.generic)?});
                    if *test {
                        v["handshake"] = serde_json::to_value(handshake(false, global, cwd)?)?;
                    }
                    writeln!(out, "{}", serde_json::to_string_pretty(&v)?)?;
                    return Ok(());
                } else {
                    writeln!(
                        out,
                        "Binary: {}\nTip: run `meh connect acp install t3-code` (or `zed`, `opencode`) to configure automatically. Add OpenCode as an ACP agent via /connect → ACP → add agent (command `opencode acp`) or /login → OpenCode CLI.\n\nT3 Code:\n{}\n\nZed:\n{}\n\nOpenCode:\n{}\n\nGeneric:\n{}",
                        exe.display(),
                        s.t3_code,
                        s.zed,
                        s.opencode,
                        s.generic
                    )?;
                }
                if *test {
                    let result = handshake(false, global, cwd)?;
                    if *json {
                        writeln!(
                            out,
                            "{}",
                            serde_json::to_string_pretty(
                                &serde_json::json!({"handshake": result})
                            )?
                        )?;
                    } else {
                        report(out, &result)?;
                    }
                }
            }
            AcpCommand::Install {
                client,
                path,
                remove,
                yes,
                no_test,
            } => {
                let target = meh_protocol::acp::AcpClientTarget::parse(client)
                    .context("unknown ACP client (expected `t3-code`, `zed`, or `opencode`)")?;
                let settings_path = match path {
                    Some(custom) => custom.clone(),
                    None => target.default_settings_path().context(
                        "could not determine home directory for client settings; pass --path",
                    )?,
                };
                let binary = meh_protocol::acp::preferred_meh_binary();
                if *remove {
                    if !*yes {
                        if !interactive {
                            bail!("--remove requires --yes when stdin is not a terminal");
                        }
                        write!(
                            out,
                            "Remove Meow Harness from {} ({})? [y/N] ",
                            target.display_name(),
                            settings_path.display()
                        )?;
                        out.flush()?;
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        if !line.trim().eq_ignore_ascii_case("y") {
                            bail!("removal cancelled");
                        }
                    }
                    if meh_protocol::acp::remove_acp_client_config(target, &settings_path)? {
                        writeln!(
                            out,
                            "Removed Meow Harness from {} ({}).",
                            target.display_name(),
                            settings_path.display()
                        )?;
                    } else {
                        writeln!(
                            out,
                            "Meow Harness was not configured in {} ({}).",
                            target.display_name(),
                            settings_path.display()
                        )?;
                    }
                } else {
                    writeln!(
                        out,
                        "Client:   {}\nSettings: {}\nCommand:  {} --acp",
                        target.display_name(),
                        settings_path.display(),
                        binary.display()
                    )?;
                    if !*yes {
                        if !interactive {
                            bail!("pass --yes when running non-interactively");
                        }
                        write!(
                            out,
                            "Write ACP configuration (creates .bak backup if file exists)? [y/N] "
                        )?;
                        out.flush()?;
                        let mut line = String::new();
                        std::io::stdin().read_line(&mut line)?;
                        if !line.trim().eq_ignore_ascii_case("y") {
                            bail!("ACP installation cancelled");
                        }
                    }
                    let outcome = meh_protocol::acp::install_acp_client_config(
                        target,
                        &settings_path,
                        &binary,
                    )?;
                    let verb = if outcome.updated {
                        "Updated"
                    } else {
                        "Configured"
                    };
                    writeln!(
                        out,
                        "✓ {verb} {} in {}",
                        target.display_name(),
                        outcome.settings_path.display()
                    )?;
                    if let Some(backup) = &outcome.backup_path {
                        writeln!(out, "  backup: {}", backup.display())?;
                    }
                    if !*no_test {
                        let result = handshake(false, global, cwd)?;
                        report(out, &result)?;
                    }
                    writeln!(
                        out,
                        "Restart {} (or reload its providers) to use Meow Harness and all configured models.",
                        target.display_name()
                    )?;
                }
            }
            AcpCommand::Test { in_process } => report(out, &handshake(*in_process, global, cwd)?)?,
        },
        ConnectCommand::Remote { command } => match command {
            RemoteCommand::List { json } => {
                let remotes = config(global, cwd)?.remotes;
                if *json {
                    writeln!(out, "{}", serde_json::to_string_pretty(&remotes)?)?;
                } else {
                    if remotes.is_empty() {
                        writeln!(out, "No remotes registered. Add one with `meh connect remote add <ID> <user@host>`.")?;
                    }
                    for r in remotes {
                        writeln!(
                            out,
                            "{:<16} {:<32} [{}]{}",
                            r.id,
                            r.display_target(),
                            r.access_mode.label(),
                            if r.enabled { "" } else { " (disabled)" }
                        )?;
                    }
                }
            }
            RemoteCommand::Add {
                id,
                target,
                port,
                identity,
                working_dir,
                mode,
                description,
            } => {
                let (user, host) = meh_core::parse_remote_target(target)?;
                let mut r = RemoteHostConfig::new(id, user, host);
                r.port = *port;
                r.identity_file = identity.clone();
                r.working_dir = working_dir.clone();
                r.access_mode = RemoteAccessMode::parse(mode).context("invalid mode")?;
                r.description = description.clone();
                r.validate()?;
                meh_config::upsert_remote_in_file(&global.join("config.toml"), &r)?;
                writeln!(
                    out,
                    "Saved remote '{}' ({}) [{}] to {}",
                    r.id,
                    r.display_target(),
                    r.access_mode.label(),
                    global.join("config.toml").display()
                )?;
                if r.access_mode == RemoteAccessMode::Allow {
                    writeln!(out,"Warning: remote_exec may auto-run commands on {} when global permission is Full Access",r.display_target())?;
                }
                writeln!(out,"Ensure the host is in known_hosts and verify its fingerprint: ssh-keyscan -p {} {}",r.port,r.host)?;
            }
            RemoteCommand::Test { id } => {
                let r = config(global, cwd)?
                    .remotes
                    .into_iter()
                    .find(|r| r.id == *id)
                    .context("remote not found")?;
                let result = meh_orchestrator::test_remote_connection(&r);
                writeln!(
                    out,
                    "{} {} — {} ({} ms)",
                    mark(result.ok),
                    r.display_target(),
                    result.message,
                    result.elapsed_ms
                )?;
                if let Some(hint) = &result.hint {
                    writeln!(out, "hint: {hint}")?;
                }
                anyhow::ensure!(result.ok, "remote connection failed");
            }
            RemoteCommand::Remove { id, yes } => {
                anyhow::ensure!(*yes, "--yes required");
                let a = meh_config::remove_remote_in_file(&global.join("config.toml"), id)?;
                let b = meh_config::remove_remote_in_file(&cwd.join(".meh/config.toml"), id)?;
                anyhow::ensure!(a || b, "remote '{id}' not found");
                writeln!(out, "Removed remote '{id}'")?;
            }
        },
        ConnectCommand::List { json } => {
            let mut servers = Vec::new();
            for (scope, p) in [
                ("global", path(global, cwd, false)),
                ("project", path(global, cwd, true)),
            ] {
                for (name, server) in mcp::load_servers(&[p])? {
                    servers.push(serde_json::json!({"name":name,"scope":scope,"preview":mcp_presets::server_config_preview(&server)}));
                }
            }
            let c = config(global, cwd)?;
            let presets: Vec<_>=MCP_CONNECTOR_CATALOG.iter().map(|p|serde_json::json!({"id":p.id,"configured":servers.iter().any(|s|s["name"]==p.id),"runtimes":p.required_runtimes.iter().chain(p.optional_apps.iter()).map(|r|serde_json::json!({"name":r,"found":meh_config::connect::detect_runtime(r).is_some()})).collect::<Vec<_>>() })).collect();
            let v = serde_json::json!({"servers":servers,"presets":presets,"binary":std::env::current_exe()?.canonicalize()?,"providers":c.providers.iter().filter(|p|p.kind == meh_core::ProviderKind::AcpAgent).collect::<Vec<_>>(),"remotes":c.remotes});
            if *json {
                writeln!(out, "{}", serde_json::to_string_pretty(&v)?)?;
            } else {
                writeln!(out, "Tools (MCP)")?;
                if servers.is_empty() {
                    writeln!(out, "  (no MCP servers configured)")?;
                }
                for s in &servers {
                    writeln!(
                        out,
                        "  ✓ {:<16} [{}] {}",
                        s["name"].as_str().unwrap_or_default(),
                        s["scope"].as_str().unwrap_or_default(),
                        s["preview"].as_str().unwrap_or_default()
                    )?;
                }
                let available: Vec<_> = MCP_CONNECTOR_CATALOG
                    .iter()
                    .filter(|p| !servers.iter().any(|s| s["name"] == p.id))
                    .map(|p| p.id)
                    .collect();
                if !available.is_empty() {
                    writeln!(out, "  available presets: {}", available.join(", "))?;
                }
                let mut runtimes: Vec<&str> = MCP_CONNECTOR_CATALOG
                    .iter()
                    .flat_map(|p| p.required_runtimes.iter().chain(p.optional_apps.iter()))
                    .copied()
                    .collect();
                runtimes.sort_unstable();
                runtimes.dedup();
                writeln!(
                    out,
                    "  runtimes: {}",
                    runtimes
                        .iter()
                        .map(|r| format!(
                            "{r} {}",
                            mark(meh_config::connect::detect_runtime(r).is_some())
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                )?;
                writeln!(out, "\nACP (T3 Code)")?;
                writeln!(
                    out,
                    "  bridge: {} --acp (see `meh connect acp t3-code`)",
                    v["binary"].as_str().unwrap_or_default()
                )?;
                for p in c
                    .providers
                    .iter()
                    .filter(|p| p.kind == meh_core::ProviderKind::AcpAgent)
                {
                    writeln!(
                        out,
                        "  agent {:<12} {} {}{}",
                        p.id,
                        p.command.as_deref().unwrap_or_default(),
                        display_command(p.args.iter().map(String::as_str)),
                        if p.enabled { "" } else { " (disabled)" }
                    )?;
                }
                writeln!(out, "\nRemotes (VPS)")?;
                if c.remotes.is_empty() {
                    writeln!(out, "  (no remotes registered)")?;
                }
                for r in &c.remotes {
                    writeln!(
                        out,
                        "  {:<16} {:<32} [{}]{}",
                        r.id,
                        r.display_target(),
                        r.access_mode.label(),
                        if r.enabled { "" } else { " (disabled)" }
                    )?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn parsing_and_confirmation() {
        for args in [
            vec!["meh", "connect", "list", "--json"],
            vec!["meh", "connect", "mcp", "catalog"],
            vec!["meh", "connect", "mcp", "add", "playwright"],
            vec!["meh", "connect", "mcp", "add-custom", "x", "--command", "x"],
            vec!["meh", "connect", "mcp", "remove", "x", "--yes"],
            vec!["meh", "connect", "acp", "test", "--in-process"],
            vec!["meh", "connect", "acp", "t3-code", "--test"],
            vec!["meh", "connect", "acp", "install", "t3-code", "--yes"],
            vec![
                "meh", "connect", "acp", "install", "zed", "--remove", "--yes",
            ],
            vec!["meh", "connect", "remote", "list"],
            vec![
                "meh",
                "connect",
                "remote",
                "add",
                "x",
                "u@host",
                "--mode",
                "read-only",
            ],
            vec!["meh", "connect", "remote", "test", "x"],
            vec!["meh", "connect", "remote", "remove", "x", "--yes"],
        ] {
            assert!(crate::Cli::try_parse_from(args.clone()).is_ok(), "{args:?}");
        }
        for args in [
            vec!["meh", "connect", "mcp", "add-custom", "x"],
            vec![
                "meh",
                "connect",
                "mcp",
                "add-custom",
                "x",
                "--command",
                "x",
                "--url",
                "https://host",
            ],
            vec!["meh", "connect", "mcp", "remove", "x"],
            vec!["meh", "connect", "remote", "remove", "x"],
            vec![
                "meh", "connect", "remote", "add", "x", "u@host", "--mode", "bad",
            ],
        ] {
            assert!(crate::Cli::try_parse_from(args).is_err());
        }
    }
    #[test]
    fn mcp_persistence_and_security() {
        let t = tempfile::tempdir().unwrap();
        let g = t.path().join("global");
        let cwd = t.path();
        let mut out = Vec::new();
        let add =
            |preset: &str, project: bool, install: bool, url: Option<String>| ConnectCommand::Mcp {
                command: McpCommand::Add {
                    preset: preset.into(),
                    project,
                    install,
                    yes: false,
                    url,
                    root: None,
                },
            };
        assert!(run_with(
            &add("playwright", false, true, None),
            &g,
            cwd,
            &mut out,
            false
        )
        .is_err());
        assert!(!g.join("mcp.json").exists());
        run_with(
            &add("playwright", false, false, None),
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        run_with(
            &add("unity", false, false, Some("https://example.com".into())),
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert_eq!(mcp::load_servers(&[g.join("mcp.json")]).unwrap().len(), 2);
        run_with(
            &add("playwright", true, false, None),
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert!(cwd.join(".meh/mcp.json").exists());
        assert!(run_with(
            &add(
                "playwright",
                false,
                false,
                Some("https://example.com".into())
            ),
            &g,
            cwd,
            &mut out,
            false
        )
        .is_err());
        let custom = ConnectCommand::Mcp {
            command: McpCommand::AddCustom {
                name: "x".into(),
                command: None,
                arg: vec![],
                url: Some("https://u:p@host".into()),
                project: false,
            },
        };
        assert!(run_with(&custom, &g, cwd, &mut out, false).is_err());
        let remove = ConnectCommand::Mcp {
            command: McpCommand::Remove {
                name: "playwright".into(),
                project: false,
                yes: true,
            },
        };
        run_with(&remove, &g, cwd, &mut out, false).unwrap();
        assert_eq!(mcp::load_servers(&[g.join("mcp.json")]).unwrap().len(), 1);
    }
    #[test]
    fn remotes_and_acp() {
        let t = tempfile::tempdir().unwrap();
        let g = t.path().join("global");
        let cwd = t.path();
        let mut out = Vec::new();
        let add = ConnectCommand::Remote {
            command: RemoteCommand::Add {
                id: "prod".into(),
                target: "u@host".into(),
                port: 22,
                identity: None,
                working_dir: None,
                mode: "ask".into(),
                description: None,
            },
        };
        run_with(&add, &g, cwd, &mut out, false).unwrap();
        run_with(
            &ConnectCommand::Remote {
                command: RemoteCommand::List { json: true },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("prod"));
        run_with(
            &ConnectCommand::Remote {
                command: RemoteCommand::Remove {
                    id: "prod".into(),
                    yes: true,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert!(run_with(
            &ConnectCommand::Remote {
                command: RemoteCommand::Test {
                    id: "missing".into()
                }
            },
            &g,
            cwd,
            &mut out,
            false
        )
        .is_err());
        run_with(
            &ConnectCommand::Acp {
                command: AcpCommand::T3Code {
                    json: false,
                    test: false,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("agent_servers"));
        assert!(String::from_utf8_lossy(&out).contains("acpRegistry"));
        let fake_t3 = t.path().join("t3-settings.json");
        std::fs::write(&fake_t3, r#"{"existing":true}"#).unwrap();
        out.clear();
        run_with(
            &ConnectCommand::Acp {
                command: AcpCommand::Install {
                    client: "t3-code".into(),
                    path: Some(fake_t3.clone()),
                    remove: false,
                    yes: true,
                    no_test: true,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        let installed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fake_t3).unwrap()).unwrap();
        assert_eq!(installed["existing"], true);
        assert_eq!(
            installed["providerInstances"]["meh"]["driver"],
            "acpRegistry"
        );
        run_with(
            &ConnectCommand::Acp {
                command: AcpCommand::Install {
                    client: "t3-code".into(),
                    path: Some(fake_t3.clone()),
                    remove: true,
                    yes: true,
                    no_test: true,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        let cleaned: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fake_t3).unwrap()).unwrap();
        assert!(cleaned["providerInstances"].get("meh").is_none());
        assert_eq!(
            crate::runtime::acp_self_test_in_process(meh_config::AppConfig::default())
                .unwrap()
                .protocol_version,
            "1"
        );
    }

    #[test]
    fn human_readable_output_and_quoting() {
        assert_eq!(
            display_arg("@playwright/mcp@latest"),
            "@playwright/mcp@latest"
        );
        assert_eq!(display_arg("my dir"), "'my dir'");
        assert_eq!(display_arg("it's"), "'it'\\''s'");
        let t = tempfile::tempdir().unwrap();
        let g = t.path().join("global");
        let mut out = Vec::new();
        run_with(
            &ConnectCommand::Mcp {
                command: McpCommand::Catalog,
            },
            &g,
            t.path(),
            &mut out,
            false,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(text.contains("npx -y @playwright/mcp@latest"), "{text}");
        assert!(text.contains("GITHUB_PERSONAL_ACCESS_TOKEN"), "{text}");
        out.clear();
        run_with(
            &ConnectCommand::List { json: false },
            &g,
            t.path(),
            &mut out,
            false,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(
            text.contains("Tools (MCP)") && text.contains("Remotes (VPS)"),
            "{text}"
        );
        assert!(
            !g.join("config.toml").exists(),
            "listing never writes config"
        );
    }
}
