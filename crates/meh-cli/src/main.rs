use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use meh_config::AppConfig;
mod ipc_runtime;
mod oauth_login;
mod runtime;
mod session_history;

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
    version,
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
    /// Register or authenticate a provider (/login)
    Login {
        /// Optional provider kind (openai_compat, anthropic_compat, claude_cli, chatgpt_oauth, etc.)
        kind: Option<String>,
    },
    /// Show registered providers, status, recovery flags, and models
    Providers {
        #[arg(long)]
        json: bool,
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
    /// Validate or inspect merged global + project configuration
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Validate ~/.meh/config.toml and .meh/config.toml without modifying them
    Validate,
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

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cwd = std::env::current_dir()?;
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

    if cli.acp {
        return runtime::serve_acp(config);
    }

    match cli.command {
        Some(Commands::Login { kind }) => match kind.as_deref() {
            Some("chatgpt") | Some("chatgpt_oauth") => oauth_login::login()?,
            _ => println!(
                "Use `meh login chatgpt` for ChatGPT, or /login in the TUI for other providers."
            ),
        },
        Some(Commands::Providers { json }) => runtime::show_providers(&config, json)?,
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
        Some(Commands::Config {
            command: ConfigCommand::Validate,
        }) => runtime::validate_config(&cwd)?,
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
