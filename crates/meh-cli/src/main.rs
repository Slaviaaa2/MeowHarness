use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use meh_config::AppConfig;
mod config_commands;
mod connect_actions;
mod connect_commands;
mod exit_summary;
mod ipc_runtime;
mod oauth_login;
mod opencode_login;
mod runtime;
mod search_commands;
mod session_history;
mod ui_style_sink;
mod update_commands;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PermissionMode {
    #[value(alias = "ask-me", alias = "ask_me")]
    Ask,
    #[value(alias = "auto_approve", alias = "auto-edit", alias = "auto_edit")]
    AutoApprove,
    #[value(alias = "full_access", alias = "full-auto", alias = "full_auto")]
    FullAccess,
    /// Legacy read-only preset (Ask + Deny on edits, shell, MCP, ACP).
    Plan,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "meh",
    version = env!("MEH_VERSION"),
    about = "Meow Harness — Lightweight Rust AI agent harness with Sakura Pink TUI, multi-provider login, reset tracking, ACP & MCP"
)]
struct Cli {
    /// Non-interactive print mode (run prompt once and exit)
    #[arg(short = 'p', long = "print")]
    print: bool,

    /// Override active provider ID
    #[arg(long)]
    provider: Option<String>,

    /// Override active model ID
    #[arg(long)]
    model: Option<String>,

    /// Override the default tool permission mode
    #[arg(long, value_enum)]
    permission_mode: Option<PermissionMode>,

    /// Override reasoning / thinking effort level (auto, low, medium, high, max)
    #[arg(long, value_parser = ["auto", "low", "medium", "high", "max", "xhigh"])]
    effort: Option<String>,

    /// Override CLI-backed provider tool mode (native, hybrid, meh_only)
    #[arg(long, alias = "cli-tools", value_parser = ["native", "cli", "hybrid", "both", "meh_only", "meh-only", "meh", "mcp"])]
    cli_tool_mode: Option<String>,

    /// Output format for print mode
    #[arg(long, value_enum, default_value = "text")]
    output_format: OutputFormat,

    /// Run as an Agent Client Protocol (ACP) server over stdio
    #[arg(long)]
    acp: bool,

    /// Prompt text when using -p/--print or direct launch
    prompt: Vec<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Manage connectors
    Connect {
        #[command(subcommand)]
        command: connect_commands::ConnectCommand,
    },
    /// List or run subagents
    Agents {
        #[command(subcommand)]
        command: Option<AgentsCommand>,
    },
    /// Register or authenticate a provider (/login)
    Login {
        /// Provider to set up: `chatgpt` (browser sign-in) or `opencode` (register the local OpenCode CLI).
        /// Other provider kinds are configured with /login in the TUI.
        kind: Option<String>,
    },
    /// Show registered providers, status, recovery flags, and models; manage them with a subcommand
    Providers {
        /// Print the provider list as JSON (when no subcommand is given)
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<ProvidersCommand>,
    },
    /// Show quota usage, reset tickets, and reset event logs
    Usage {
        #[arg(long, conflicts_with_all = ["record_ticket", "use_ticket"])]
        logs: bool,
        #[arg(long)]
        provider: Option<String>,
        /// Record a ticket already used outside meh (does not trigger a reset).
        #[arg(long, requires = "ticket_label")]
        record_ticket: Option<String>,
        /// Label of the externally used ticket.
        #[arg(long, requires = "record_ticket")]
        ticket_label: Option<String>,
        /// Optional note about the external reset.
        #[arg(long, requires = "record_ticket")]
        note: Option<String>,
        /// Redeem a real provider reset ticket (requires --yes).
        #[arg(long, requires_all = ["ticket_id", "yes"], conflicts_with_all = ["logs", "record_ticket"])]
        use_ticket: Option<String>,
        /// Reset ticket ID to redeem.
        #[arg(long, requires = "use_ticket")]
        ticket_id: Option<String>,
        /// Confirm that the provider will consume this reset ticket.
        #[arg(long, requires = "use_ticket")]
        yes: bool,
    },
    /// Show token usage totals and session history
    History {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        days: Option<u32>,
    },
    /// List or message other live meh sessions
    Sessions {
        #[command(subcommand)]
        command: Option<SessionsCommand>,
    },
    /// Manage autonomous /goal runs
    Goal {
        #[arg(required_unless_present = "resume", conflicts_with = "resume")]
        objective: Option<String>,
        /// Command that must succeed before the goal can complete
        #[arg(long, required_unless_present = "resume", conflicts_with = "resume")]
        verify: Option<String>,
        /// Resume a saved goal in the current project
        #[arg(long, conflicts_with_all = ["objective", "verify"])]
        resume: Option<uuid::Uuid>,
    },
    /// Run as MCP server or manage external MCP servers
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Search the web (RustXNG first, then Tavily/Brave/Exa/SearXNG/DuckDuckGo fallback)
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Search {
        #[command(subcommand)]
        command: Option<search_commands::SearchSubcommand>,
        #[command(flatten)]
        args: search_commands::SearchArgs,
    },
    /// Validate or inspect merged global + project configuration
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Check for updates or self-update meh (alias: upgrade)
    #[command(visible_alias = "upgrade")]
    Update(update_commands::UpdateArgs),
}

#[derive(Debug, Subcommand)]
enum AgentsCommand {
    /// List enabled providers
    List,
    /// Run a subagent once
    Run {
        target: String,
        #[arg(required = true)]
        prompt: Vec<String>,
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(long)]
        worktree: bool,
    },
}

/// `meh config` subcommands. Keys are dotted (`general.default_model`) or bare (`default_model`).
#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// List every setting with effective value and source
    List {
        /// Print a JSON array instead of grouped text
        #[arg(long)]
        json: bool,
    },
    /// Print the effective value of one setting
    Get {
        /// Setting key, dotted (general.default_model) or bare (default_model)
        key: String,
    },
    /// Set one setting in ~/.meh/config.toml, or in the project with --project
    Set {
        /// Setting key, dotted (general.default_model) or bare (default_model)
        key: String,
        /// New value; booleans accept on/off/yes/no/1/0, and an empty value clears optional settings
        value: String,
        /// Write to <cwd>/.meh/config.toml instead of ~/.meh/config.toml
        #[arg(long)]
        project: bool,
    },
    /// Remove one setting override so the default or the other scope applies
    Reset {
        /// Setting key, dotted (general.default_model) or bare (default_model)
        key: String,
        /// Remove from <cwd>/.meh/config.toml instead of ~/.meh/config.toml
        #[arg(long)]
        project: bool,
    },
    /// Show the global and project config file locations
    Path,
    /// Validate ~/.meh/config.toml and .meh/config.toml without modifying them
    Validate,
}

/// `meh providers` management subcommands. Changes apply to every config file that defines the provider.
#[derive(Debug, Subcommand)]
enum ProvidersCommand {
    /// Enable a provider
    Enable {
        /// Provider ID
        id: String,
    },
    /// Disable a provider
    Disable {
        /// Provider ID
        id: String,
    },
    /// Update a provider's display name, base URL, or default model
    Set {
        /// Provider ID
        id: String,
        /// New display name (must not be empty)
        #[arg(long)]
        display_name: Option<String>,
        /// New base URL (http:// or https://); an empty string clears it
        #[arg(long)]
        base_url: Option<String>,
        /// New default model ID; an empty string clears it
        #[arg(long)]
        default_model: Option<String>,
    },
    /// Remove a provider and any default that references it (requires --yes)
    Remove {
        /// Provider ID
        id: String,
        /// Confirm removal
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SessionsCommand {
    /// List running sessions
    List,
    /// Send a message to a running session
    Send { id: String, text: Vec<String> },
    /// Send a structured handoff to a running session
    Handoff {
        id: String,
        #[arg(long)]
        summary: String,
        #[arg(long = "file")]
        files: Vec<std::path::PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum McpCommand {
    /// List configured MCP servers
    List,
    Serve {
        /// Serve Streamable HTTP instead of stdio (loopback only).
        #[arg(long)]
        http: bool,
        /// HTTP loopback listen address (default 127.0.0.1:3000).
        #[arg(long, requires = "http")]
        bind: Option<std::net::SocketAddr>,
        /// Allow MCP clients to invoke configured providers as subagents.
        #[arg(long)]
        allow_spawn: bool,
        /// Allow MCP clients to send messages to local sessions.
        #[arg(long)]
        allow_session_send: bool,
    },
}

#[cfg(test)]
mod usage_args_tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("meh").chain(args.iter().copied()))
    }
    #[test]
    fn agents_arguments_parse() {
        for args in [
            vec!["meh", "agents"],
            vec!["meh", "agents", "list"],
            vec![
                "meh",
                "agents",
                "run",
                "openrouter:gpt-4o",
                "hello",
                "world",
                "--role",
                "reviewer",
                "--worktree",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
    }

    #[test]
    fn use_ticket_requires_confirmation_and_ticket_id_and_conflicts() {
        assert!(parse(&["usage", "--use-ticket", "p", "--ticket-id", "t", "--yes"]).is_ok());
        assert!(parse(&["usage", "--use-ticket", "p", "--ticket-id", "t"]).is_err());
        assert!(parse(&["usage", "--use-ticket", "p", "--yes"]).is_err());
        assert!(parse(&[
            "usage",
            "--use-ticket",
            "p",
            "--ticket-id",
            "t",
            "--yes",
            "--logs"
        ])
        .is_err());
        assert!(parse(&[
            "usage",
            "--use-ticket",
            "p",
            "--ticket-id",
            "t",
            "--yes",
            "--record-ticket",
            "p",
            "--ticket-label",
            "x"
        ])
        .is_err());
    }

    #[test]
    fn config_validate_subcommand_parses() {
        let parsed = parse(&["config", "validate"]).expect("config validate should parse");
        assert!(matches!(
            parsed.command,
            Some(Commands::Config {
                command: ConfigCommand::Validate
            })
        ));
    }
}

#[cfg(test)]
mod config_provider_args_tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("meh").chain(args.iter().copied()))
    }

    #[test]
    fn providers_without_subcommand_lists() {
        let cli = parse(&["providers"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Providers {
                json: false,
                command: None
            })
        ));
        let cli = parse(&["providers", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Providers {
                json: true,
                command: None
            })
        ));
    }

    #[test]
    fn providers_enable_disable_parse() {
        assert!(matches!(
            parse(&["providers", "enable", "x"]).unwrap().command,
            Some(Commands::Providers {
                command: Some(ProvidersCommand::Enable { ref id }),
                ..
            }) if id == "x"
        ));
        assert!(matches!(
            parse(&["providers", "disable", "x"]).unwrap().command,
            Some(Commands::Providers {
                command: Some(ProvidersCommand::Disable { ref id }),
                ..
            }) if id == "x"
        ));
    }

    #[test]
    fn providers_set_keeps_empty_base_url_as_some_empty() {
        let cli = parse(&["providers", "set", "x", "--base-url", ""]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Providers {
                command: Some(ProvidersCommand::Set {
                    base_url: Some(ref url),
                    display_name: None,
                    default_model: None,
                    ..
                }),
                ..
            }) if url.is_empty()
        ));
    }

    #[test]
    fn providers_remove_requires_yes() {
        assert!(parse(&["providers", "remove", "x"]).is_err());
        assert!(matches!(
            parse(&["providers", "remove", "x", "--yes"])
                .unwrap()
                .command,
            Some(Commands::Providers {
                command: Some(ProvidersCommand::Remove { yes: true, .. }),
                ..
            })
        ));
    }

    #[test]
    fn config_subcommands_parse() {
        assert!(matches!(
            parse(&["config", "list", "--json"]).unwrap().command,
            Some(Commands::Config {
                command: ConfigCommand::List { json: true }
            })
        ));
        assert!(matches!(
            parse(&["config", "get", "k"]).unwrap().command,
            Some(Commands::Config {
                command: ConfigCommand::Get { ref key }
            }) if key == "k"
        ));
        assert!(matches!(
            parse(&["config", "set", "k", "v", "--project"]).unwrap().command,
            Some(Commands::Config {
                command: ConfigCommand::Set { project: true, ref value, .. }
            }) if value == "v"
        ));
        assert!(matches!(
            parse(&["config", "reset", "k", "--project"])
                .unwrap()
                .command,
            Some(Commands::Config {
                command: ConfigCommand::Reset { project: true, .. }
            })
        ));
        assert!(matches!(
            parse(&["config", "path"]).unwrap().command,
            Some(Commands::Config {
                command: ConfigCommand::Path
            })
        ));
        assert!(matches!(
            parse(&["config", "validate"]).unwrap().command,
            Some(Commands::Config {
                command: ConfigCommand::Validate
            })
        ));
    }

    #[test]
    fn update_and_upgrade_subcommands_parse() {
        let check = parse(&["update", "--check", "--json"]).unwrap();
        assert!(matches!(
            check.command,
            Some(Commands::Update(ref a)) if a.check && a.json && !a.nightly
        ));
        let alias = parse(&["upgrade", "--nightly", "--with-rustxng", "--yes"]).unwrap();
        assert!(matches!(
            alias.command,
            Some(Commands::Update(ref a)) if a.nightly && a.with_rustxng && a.yes
        ));
        assert!(parse(&["update", "--nightly", "--version", "v0.1.0"]).is_err());
    }

    #[test]
    fn cli_tool_mode_flag_and_alias_parse() {
        let m1 = parse(&["--cli-tool-mode", "hybrid"]).unwrap();
        assert_eq!(m1.cli_tool_mode.as_deref(), Some("hybrid"));
        let m2 = parse(&["--cli-tools", "meh_only"]).unwrap();
        assert_eq!(m2.cli_tool_mode.as_deref(), Some("meh_only"));
        let m3 = parse(&["--cli-tools", "native"]).unwrap();
        assert_eq!(m3.cli_tool_mode.as_deref(), Some("native"));
        assert!(parse(&["--cli-tool-mode", "invalid"]).is_err());
    }
}

/// Prints a subcommand report followed by a newline.
fn print_report(report: String) {
    println!("{report}");
}

fn main() -> Result<()> {
    meh_providers::local_time::init_local_offset();
    let cli = Cli::parse();
    let cwd = std::env::current_dir()?;
    let global_path = meh_config::global_meh_dir().join("config.toml");
    // These run before the merged config is loaded, because loading it can initialize ~/.meh/config.toml.
    match &cli.command {
        Some(Commands::Connect { command }) => {
            return connect_commands::run(
                command,
                &meh_config::global_meh_dir(),
                &cwd,
                &mut std::io::stdout(),
            );
        }
        Some(Commands::Config { command }) => {
            print_report(config_commands::dispatch(command, &global_path, &cwd)?);
            return Ok(());
        }
        Some(Commands::Update(args)) => {
            return update_commands::run(args, &mut std::io::stdout());
        }
        Some(Commands::Providers {
            command: Some(command),
            ..
        }) => {
            print_report(config_commands::providers(command, &global_path, &cwd)?);
            return Ok(());
        }
        Some(Commands::Login { kind: Some(kind) }) if opencode_login::is_opencode_kind(kind) => {
            print_report(opencode_login::run_login_opencode(&global_path)?);
            return Ok(());
        }
        _ => {}
    }
    let mut config = AppConfig::load_merged(Some(&cwd))?;
    if let Some(mode) = cli.permission_mode {
        let policy = match mode {
            PermissionMode::Ask => {
                let mut p = config.effective_permissions();
                p.mode = meh_core::PermissionMode::Ask;
                p
            }
            PermissionMode::AutoApprove => {
                let mut p = config.effective_permissions();
                p.mode = meh_core::PermissionMode::AutoApprove;
                p
            }
            PermissionMode::FullAccess => {
                let mut p = config.effective_permissions();
                p.mode = meh_core::PermissionMode::FullAccess;
                p
            }
            PermissionMode::Plan => meh_core::PermissionPolicy::read_only_plan(),
        };
        config.set_permissions(policy);
    }
    if let Some(raw_effort) = cli.effort.as_deref() {
        if let Some(effort) = meh_core::ReasoningEffort::parse(raw_effort) {
            config.general.reasoning_effort = effort;
        }
    }
    if let Some(raw_cli_tool_mode) = cli.cli_tool_mode.as_deref() {
        if let Some(mode) = meh_core::CliToolMode::parse(raw_cli_tool_mode) {
            config.general.cli_tool_mode = mode;
        }
    }

    if cli.acp {
        return runtime::serve_acp(config);
    }

    match cli.command {
        Some(Commands::Connect { .. }) => unreachable!(),
        Some(Commands::Update(_)) => unreachable!(),
        Some(Commands::Agents { command }) => match command {
            None | Some(AgentsCommand::List) => {
                for p in config.providers.iter().filter(|p| p.enabled) {
                    println!(
                        "{}\t{}",
                        p.id,
                        p.default_model.as_deref().unwrap_or("(no default model)")
                    );
                }
            }
            Some(AgentsCommand::Run {
                target,
                prompt,
                role,
                worktree,
            }) => runtime::run_agent(&config, &cwd, &target, prompt.join(" "), role, worktree)?,
        },
        Some(Commands::Login { kind }) => match kind.as_deref() {
            Some("chatgpt") | Some("chatgpt_oauth") => oauth_login::login()?,
            _ => println!(
                "Use `meh login chatgpt` for ChatGPT, `meh login opencode` for OpenCode, or /login in the TUI for other providers."
            ),
        },
        Some(Commands::Providers {
            json,
            command: None,
        }) => runtime::show_providers(&config, json)?,
        Some(Commands::Providers {
            command: Some(command),
            ..
        }) => print_report(config_commands::providers(&command, &global_path, &cwd)?),
        Some(Commands::Usage {
            logs,
            provider,
            record_ticket,
            ticket_label,
            note,
            use_ticket,
            ticket_id,
            yes: _,
        }) => {
            if let Some(provider_id) = use_ticket {
                runtime::use_reset_ticket(
                    &config,
                    &provider_id,
                    ticket_id.as_deref().expect("clap requires ticket id"),
                )?;
            } else if let Some(provider_id) = record_ticket {
                runtime::record_external_ticket(
                    &config,
                    &provider_id,
                    ticket_label
                        .as_deref()
                        .expect("clap requires a ticket label"),
                    note.as_deref().unwrap_or(""),
                )?;
                println!("External ticket use recorded. No provider reset was triggered.");
            } else {
                runtime::show_usage(&config, logs, provider.as_deref())?;
            }
        }
        Some(Commands::History { provider, days }) => {
            runtime::show_history(provider.as_deref(), days)?;
        }
        Some(Commands::Search { command, args }) => {
            search_commands::dispatch(&config, command, args)?;
        }
        Some(Commands::Sessions {
            command: None | Some(SessionsCommand::List),
        }) => ipc_runtime::show_sessions()?,
        Some(Commands::Sessions {
            command: Some(SessionsCommand::Send { id, text }),
        }) => {
            if text.is_empty() {
                anyhow::bail!("message text is required");
            }
            ipc_runtime::send_message(&id, text.join(" "))?;
        }
        Some(Commands::Sessions {
            command: Some(SessionsCommand::Handoff { id, summary, files }),
        }) => {
            if summary.trim().is_empty() {
                anyhow::bail!("handoff summary is required");
            }
            ipc_runtime::send_handoff(&id, summary, files)?;
        }
        Some(Commands::Goal {
            objective,
            verify,
            resume,
        }) => {
            if let Some(id) = resume {
                runtime::resume_goal(config, id, None)?;
            } else {
                runtime::run_goal(
                    config,
                    objective.expect("clap requires an objective"),
                    verify.expect("clap requires verification"),
                    None,
                )?;
            }
        }
        Some(Commands::Mcp {
            command: McpCommand::List,
        }) => runtime::show_mcp_list()?,
        Some(Commands::Mcp {
            command:
                McpCommand::Serve {
                    http,
                    bind,
                    allow_spawn,
                    allow_session_send,
                },
        }) => {
            if http {
                let address =
                    bind.unwrap_or_else(|| "127.0.0.1:3000".parse().expect("valid default"));
                runtime::serve_mcp_http(config, allow_spawn, allow_session_send, address)?;
            } else {
                runtime::serve_mcp(config, allow_spawn, allow_session_send)?;
            }
        }
        Some(Commands::Config { command }) => {
            print_report(config_commands::dispatch(&command, &global_path, &cwd)?)
        }
        None if cli.print => {
            runtime::print_completion(
                &config,
                cli.provider.as_deref(),
                cli.model.as_deref(),
                &cli.prompt.join(" "),
                matches!(cli.output_format, OutputFormat::Json),
            )?;
        }
        None => {
            runtime::run_tui(config)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod goal_cli_tests {
    use super::*;
    #[test]
    fn parses_report_filters() {
        for args in [
            vec!["meh", "usage", "--provider", "x"],
            vec!["meh", "usage", "--logs", "--provider", "x"],
            vec!["meh", "providers", "--json"],
            vec!["meh", "history", "--provider", "x", "--days", "7"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
        assert!(Cli::try_parse_from(["meh", "history", "--days", "0"]).is_err());
    }
    #[test]
    fn parses_new_global_options_and_list_commands() {
        for mode in [
            "ask",
            "ask-me",
            "auto-approve",
            "auto_approve",
            "auto-edit",
            "auto_edit",
            "plan",
            "full-access",
            "full_access",
            "full-auto",
            "full_auto",
        ] {
            assert!(Cli::try_parse_from([
                "meh",
                "--permission-mode",
                mode,
                "--output-format",
                "json",
                "-p",
                "hello"
            ])
            .is_ok());
        }
        assert!(Cli::try_parse_from(["meh", "sessions", "list"]).is_ok());
        assert!(Cli::try_parse_from(["meh", "mcp", "list"]).is_ok());
    }
    #[test]
    fn ticket_record_requires_provider_and_label_and_excludes_logs() {
        assert!(Cli::try_parse_from(["meh", "usage", "--record-ticket", "p"]).is_err());
        assert!(Cli::try_parse_from(["meh", "usage", "--ticket-label", "bonus"]).is_err());
        assert!(Cli::try_parse_from([
            "meh",
            "usage",
            "--logs",
            "--record-ticket",
            "p",
            "--ticket-label",
            "bonus"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "meh",
            "usage",
            "--record-ticket",
            "p",
            "--ticket-label",
            "bonus"
        ])
        .is_ok());
    }
    #[test]
    fn http_bind_requires_http_option() {
        assert!(Cli::try_parse_from(["meh", "mcp", "serve", "--bind", "127.0.0.1:3001"]).is_err());
        let cli = Cli::try_parse_from([
            "meh",
            "mcp",
            "serve",
            "--http",
            "--bind",
            "127.0.0.1:3001",
            "--allow-spawn",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Mcp {
                command: McpCommand::Serve {
                    http: true,
                    bind: Some(_),
                    allow_spawn: true,
                    allow_session_send: false
                }
            })
        ));
    }
    #[test]
    fn saved_goal_resume_is_exclusive_with_new_goal_arguments() {
        let id = uuid::Uuid::new_v4();
        let text = id.to_string();
        let cli = Cli::try_parse_from(["meh", "goal", "--resume", &text]).unwrap();
        assert!(
            matches!(cli.command, Some(Commands::Goal { resume: Some(value), objective: None, verify: None }) if value == id)
        );
        assert!(Cli::try_parse_from([
            "meh", "goal", "task", "--verify", "true", "--resume", &text
        ])
        .is_err());
        assert!(Cli::try_parse_from(["meh", "goal", "--resume", "invalid"]).is_err());
    }
    #[test]
    fn goal_requires_explicit_verification_command() {
        assert!(Cli::try_parse_from(["meh", "goal", "task"]).is_err());
        let cli = Cli::try_parse_from(["meh", "goal", "task", "--verify", "cargo test"]).unwrap();
        assert!(
            matches!(cli.command, Some(Commands::Goal { objective: Some(objective), verify: Some(verify), resume: None }) if objective == "task" && verify == "cargo test")
        );
    }
}
