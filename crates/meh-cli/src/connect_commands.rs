use anyhow::{bail, Context, Result};
use clap::Subcommand;
use meh_core::{App, AppLink, RemoteAccessMode, RemoteHostConfig, MCP_CONNECTOR_CATALOG};
use meh_protocol::{integrations, mcp, mcp_presets};
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// `meh connect` — connector hub: MCP tools, apps that use meh, ACP agents meh drives,
/// and SSH remotes.
#[derive(Debug, Subcommand)]
pub enum ConnectCommand {
    /// Summarize MCP servers, app integrations, ACP agents, and remotes
    List {
        #[arg(long)]
        json: bool,
    },
    /// Curated MCP connector catalog and mcp.json management
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Use Meow Harness from other apps (T3 Code, Zed, JetBrains, OpenCode, Orca, …)
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    /// External ACP agents that Meow Harness drives as providers
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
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
fn parse_app(raw: &str) -> std::result::Result<App, String> {
    App::parse(raw).ok_or_else(|| {
        let known: Vec<_> = App::ALL.iter().map(|a| a.id()).collect();
        format!("unknown app (expected one of: {})", known.join(", "))
    })
}

#[derive(Debug, Subcommand)]
pub enum AppCommand {
    /// Show which apps are set up to use Meow Harness
    List {
        #[arg(long)]
        json: bool,
    },
    /// Print an app's settings entry, or the values to enter for apps set up by hand
    Show {
        #[arg(value_parser = parse_app)]
        app: App,
    },
    /// Register Meow Harness in an app's settings (keeps other settings, writes a .bak)
    Setup {
        #[arg(value_parser = parse_app)]
        app: App,
        /// Settings file to edit instead of the app's default
        #[arg(long)]
        path: Option<PathBuf>,
        /// Skip the confirmation prompt
        #[arg(long)]
        yes: bool,
        /// Skip the `meh --acp` handshake test after setting up an ACP app
        #[arg(long)]
        no_test: bool,
    },
    /// Remove the Meow Harness entry from an app's settings
    Remove {
        #[arg(value_parser = parse_app)]
        app: App,
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
    /// Run an ACP `initialize` handshake against `meh --acp`
    Test {
        /// Test the in-process ACP server instead of spawning `meh --acp`
        #[arg(long)]
        in_process: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// List ACP agents registered as providers
    List {
        #[arg(long)]
        json: bool,
    },
    /// Register an ACP agent, e.g. `meh connect agent add opencode opencode acp`
    Add {
        id: String,
        command: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Remove an ACP agent (requires --yes)
    Remove {
        id: String,
        #[arg(long, required = true)]
        yes: bool,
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

/// `y` on stdin; non-interactive callers must pass `--yes` instead.
fn confirm(out: &mut dyn Write, interactive: bool, question: &str) -> Result<()> {
    if !interactive {
        bail!("pass --yes when running non-interactively");
    }
    write!(out, "{question} [y/N] ")?;
    out.flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    if !line.trim().eq_ignore_ascii_case("y") {
        bail!("cancelled");
    }
    Ok(())
}

fn apps_json() -> serde_json::Value {
    App::ALL
        .iter()
        .map(|&app| {
            let status = integrations::inspect(app, None);
            serde_json::json!({
                "id": app.id(),
                "name": app.display_name(),
                "link": app.link(),
                "settings_path": status.settings_path,
                "configured_command": status.configured_command,
            })
        })
        .collect()
}

fn write_apps(out: &mut dyn Write) -> Result<()> {
    for &app in &App::ALL {
        let status = integrations::inspect(app, None);
        let state = match (&status.settings_path, &status.configured_command) {
            (None, _) => "manual setup (`meh connect app show <app>`)".to_string(),
            (Some(path), Some(_)) => format!("✓ set up ({})", path.display()),
            (Some(path), None) => format!("not set up ({})", path.display()),
        };
        writeln!(
            out,
            "  {:<11} {:<17} {:<15} {state}",
            app.id(),
            app.display_name(),
            app.link().label()
        )?;
    }
    Ok(())
}

fn write_agents(out: &mut dyn Write, agents: &[&meh_core::ProviderConfig]) -> Result<()> {
    if agents.is_empty() {
        writeln!(
            out,
            "  (none; e.g. `meh connect agent add opencode opencode acp`)"
        )?;
    }
    for p in agents {
        writeln!(
            out,
            "  {:<12} {}{}",
            p.id,
            display_command(
                std::iter::once(p.command.as_deref().unwrap_or_default())
                    .chain(p.args.iter().map(String::as_str))
            ),
            if p.enabled { "" } else { " (disabled)" }
        )?;
    }
    Ok(())
}

fn write_app_setup(out: &mut dyn Write, app: App, binary: &Path) -> Result<()> {
    writeln!(
        out,
        "{} — runs meh as its {}\n{}",
        app.display_name(),
        app.link().label(),
        app.summary()
    )?;
    if let Some(steps) = app.manual_steps() {
        writeln!(out, "\n{steps}")?;
    } else if let Some(path) = app.settings_path() {
        writeln!(out, "\nSettings file: {}", path.display())?;
    }
    writeln!(out, "\n{}", integrations::snippet(app, binary))?;
    Ok(())
}

fn run_app(
    command: &AppCommand,
    global: &Path,
    cwd: &Path,
    out: &mut dyn Write,
    interactive: bool,
) -> Result<()> {
    let binary = integrations::preferred_meh_binary();
    match command {
        AppCommand::List { json } => {
            if *json {
                writeln!(out, "{}", serde_json::to_string_pretty(&apps_json())?)?;
            } else {
                writeln!(out, "Apps (binary {})", binary.display())?;
                write_apps(out)?;
            }
        }
        AppCommand::Show { app } => write_app_setup(out, *app, &binary)?,
        AppCommand::Setup {
            app,
            path,
            yes,
            no_test,
        } => {
            let Some(settings) = path.clone().or_else(|| app.settings_path()) else {
                if app.manual_steps().is_some() {
                    // Nothing to write: the app keeps this in its own UI.
                    return write_app_setup(out, *app, &binary);
                }
                bail!(
                    "cannot locate the {} settings file; pass --path",
                    app.display_name()
                );
            };
            let launch = display_command(
                std::iter::once(binary.to_string_lossy().as_ref())
                    .chain(app.link().args().iter().copied()),
            );
            writeln!(
                out,
                "App:      {}\nSettings: {}\nLaunch:   {launch}",
                app.display_name(),
                settings.display()
            )?;
            if !*yes {
                confirm(
                    out,
                    interactive,
                    "Write the entry (other settings are kept, a .bak is written)?",
                )?;
            }
            let outcome = integrations::install(*app, Some(&settings), &binary)?;
            let verb = if outcome.updated { "Updated" } else { "Set up" };
            writeln!(
                out,
                "✓ {verb} {} in {}",
                app.display_name(),
                outcome.settings_path.display()
            )?;
            if let Some(backup) = &outcome.backup_path {
                writeln!(out, "  backup: {}", backup.display())?;
            }
            if app.link() == AppLink::Acp && !*no_test {
                report(out, &handshake(false, global, cwd)?)?;
            }
            writeln!(out, "Restart {} to use Meow Harness.", app.display_name())?;
        }
        AppCommand::Remove { app, path, yes } => {
            let settings = path.clone().or_else(|| app.settings_path());
            if !*yes {
                let target = settings
                    .as_ref()
                    .map(|p| format!(" ({})", p.display()))
                    .unwrap_or_default();
                confirm(
                    out,
                    interactive,
                    &format!("Remove Meow Harness from {}{target}?", app.display_name()),
                )?;
            }
            let removed = integrations::remove(*app, settings.as_deref())?;
            writeln!(
                out,
                "{} {}.",
                if removed {
                    "Removed Meow Harness from"
                } else {
                    "Meow Harness was not set up in"
                },
                app.display_name()
            )?;
        }
        AppCommand::Test { in_process } => report(out, &handshake(*in_process, global, cwd)?)?,
    }
    Ok(())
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
        ConnectCommand::App { command } => run_app(command, global, cwd, out, interactive)?,
        ConnectCommand::Agent { command } => match command {
            AgentCommand::List { json } => {
                let config = config(global, cwd)?;
                let agents: Vec<_> = config
                    .providers
                    .iter()
                    .filter(|p| p.kind == meh_core::ProviderKind::AcpAgent)
                    .collect();
                if *json {
                    writeln!(out, "{}", serde_json::to_string_pretty(&agents)?)?;
                } else {
                    write_agents(out, &agents)?;
                }
            }
            AgentCommand::Add { id, command, args } => {
                let message = crate::connect_actions::add_acp_agent(
                    &global.join("config.toml"),
                    id,
                    command,
                    args,
                )?;
                writeln!(out, "{message}\nSelect its models with /model.")?;
            }
            AgentCommand::Remove { id, yes } => {
                anyhow::ensure!(*yes, "--yes required");
                let message = crate::connect_actions::remove_acp_agent(
                    &global.join("config.toml"),
                    cwd,
                    id,
                    &config(global, cwd)?,
                )?;
                writeln!(out, "{message}")?;
            }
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
            let binary = integrations::preferred_meh_binary();
            let agents: Vec<_> = c
                .providers
                .iter()
                .filter(|p| p.kind == meh_core::ProviderKind::AcpAgent)
                .collect();
            let v = serde_json::json!({"servers":servers,"presets":presets,"binary":binary,"apps":apps_json(),"agents":agents,"remotes":c.remotes});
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
                writeln!(out, "\nApps (binary {})", binary.display())?;
                write_apps(out)?;
                writeln!(out, "\nAgents (ACP)")?;
                write_agents(out, &agents)?;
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
            vec!["meh", "connect", "app", "list", "--json"],
            vec!["meh", "connect", "app", "test", "--in-process"],
            vec!["meh", "connect", "app", "show", "orca"],
            vec!["meh", "connect", "app", "setup", "t3", "--yes"],
            vec![
                "meh",
                "connect",
                "app",
                "setup",
                "jetbrains",
                "--path",
                "/tmp/a.json",
            ],
            vec!["meh", "connect", "app", "remove", "zed", "--yes"],
            vec!["meh", "connect", "agent", "list"],
            vec![
                "meh", "connect", "agent", "add", "oc", "opencode", "acp", "--flag",
            ],
            vec!["meh", "connect", "agent", "remove", "oc", "--yes"],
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
            vec!["meh", "connect", "app", "setup", "vscode"],
            vec!["meh", "connect", "agent", "remove", "oc"],
            vec!["meh", "connect", "acp", "test"],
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
            &ConnectCommand::App {
                command: AppCommand::Show { app: App::T3Code },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("acpRegistry"));
        out.clear();
        run_with(
            &ConnectCommand::App {
                command: AppCommand::Setup {
                    app: App::Orca,
                    path: None,
                    yes: false,
                    no_test: true,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        assert!(
            text.contains("Add custom agent") && text.contains("Command:"),
            "{text}"
        );
        let fake_t3 = t.path().join("t3-settings.json");
        std::fs::write(&fake_t3, r#"{"existing":true}"#).unwrap();
        let setup = |remove: bool| ConnectCommand::App {
            command: if remove {
                AppCommand::Remove {
                    app: App::T3Code,
                    path: Some(fake_t3.clone()),
                    yes: true,
                }
            } else {
                AppCommand::Setup {
                    app: App::T3Code,
                    path: Some(fake_t3.clone()),
                    yes: true,
                    no_test: true,
                }
            },
        };
        // Without --yes a non-interactive run writes nothing.
        assert!(run_with(
            &ConnectCommand::App {
                command: AppCommand::Setup {
                    app: App::T3Code,
                    path: Some(fake_t3.clone()),
                    yes: false,
                    no_test: true,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .is_err());
        assert_eq!(
            std::fs::read_to_string(&fake_t3).unwrap(),
            r#"{"existing":true}"#
        );
        run_with(&setup(false), &g, cwd, &mut out, false).unwrap();
        let installed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fake_t3).unwrap()).unwrap();
        assert_eq!(installed["existing"], true);
        assert_eq!(
            installed["providerInstances"]["meh"]["driver"],
            "acpRegistry"
        );
        run_with(&setup(true), &g, cwd, &mut out, false).unwrap();
        let cleaned: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fake_t3).unwrap()).unwrap();
        assert!(cleaned["providerInstances"].get("meh").is_none());
        out.clear();
        run_with(
            &ConnectCommand::Agent {
                command: AgentCommand::Add {
                    id: "oc".into(),
                    command: "opencode".into(),
                    args: vec!["acp".into()],
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        out.clear();
        run_with(
            &ConnectCommand::Agent {
                command: AgentCommand::List { json: false },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("opencode acp"));
        run_with(
            &ConnectCommand::Agent {
                command: AgentCommand::Remove {
                    id: "oc".into(),
                    yes: true,
                },
            },
            &g,
            cwd,
            &mut out,
            false,
        )
        .unwrap();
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
            ["Tools (MCP)", "Apps", "Agents (ACP)", "Remotes (VPS)"]
                .iter()
                .all(|section| text.contains(section)),
            "{text}"
        );
        assert!(
            !g.join("config.toml").exists(),
            "listing never writes config"
        );
    }
}
