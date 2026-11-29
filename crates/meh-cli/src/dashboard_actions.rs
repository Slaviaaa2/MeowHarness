use super::*;
use meh_providers::ConversationMessage;

pub(super) fn skills(reg: &meh_config::skills::SkillRegistry) -> String {
    if reg.skills.is_empty() {
        return "No skills found.".into();
    }
    reg.skills
        .values()
        .map(|s| {
            format!(
                "{} ({:?}): {}",
                s.metadata.name, s.metadata.source, s.metadata.description
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub(super) fn context(
    reg: &meh_config::skills::SkillRegistry,
    runner: &ConversationRunner,
    mode: &str,
) -> String {
    let bytes = runner.system_prompt.as_ref().map_or(0, String::len);
    format!("Instruction files: {}\nSkills ({}): {}\nSystem prompt: {bytes} bytes (~{} tokens)\nConversation threads: {}; messages: {}\nConnected MCP tools: {}\nPermission mode: {mode}", reg.instruction_docs.iter().map(|d| d.path.display().to_string()).collect::<Vec<_>>().join(", "), reg.skills.len(), reg.skills.keys().cloned().collect::<Vec<_>>().join(", "), bytes / 4, runner.history.len(), runner.history.values().map(Vec::len).sum::<usize>(), runner.mcp.as_ref().map_or(0, |m| m.0.tools().len()))
}
pub(super) fn compact_messages(
    messages: Vec<ConversationMessage>,
    keep: usize,
) -> (Vec<ConversationMessage>, usize) {
    if messages.len() <= keep {
        return (messages, 0);
    }
    let target = messages.len() - keep;
    let Some(cut) = (1..=target)
        .rev()
        .find(|&i| matches!(messages[i], ConversationMessage::User { .. }))
    else {
        return (messages, 0);
    };
    let mut summary = format!("[Compacted summary of {cut} earlier messages]\n");
    for m in &messages[..cut] {
        let text = match m {
            ConversationMessage::User { text } | ConversationMessage::Assistant { text, .. } => {
                text
            }
            _ => continue,
        };
        for c in text.chars().take(200) {
            if summary.chars().count() >= 2000 {
                break;
            }
            summary.push(c);
        }
        if summary.chars().count() < 2000 {
            summary.push('\n');
        }
    }
    let mut result = vec![ConversationMessage::User { text: summary }];
    result.extend(messages.into_iter().skip(cut));
    (result, cut - 1)
}
pub(super) fn mcp(
    servers: &std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    runner: &ConversationRunner,
) -> String {
    let tools = runner
        .mcp
        .as_ref()
        .map(|m| {
            m.0.tools()
                .iter()
                .map(|t| t.name.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    mcp_report(servers, &tools)
}
/// Configured servers (secrets redacted by `cli_commands::format_mcp_list`) plus live tools.
fn mcp_report(
    servers: &std::collections::BTreeMap<String, meh_protocol::mcp::ServerConfig>,
    tools: &[String],
) -> String {
    format!(
        "{}\nConnected tools ({}): {}",
        super::cli_commands::format_mcp_list(servers),
        tools.len(),
        if tools.is_empty() {
            "(none)".into()
        } else {
            tools.join(", ")
        }
    )
}
pub(super) fn providers(config: &AppConfig, data: &DashboardData, acp: bool) -> String {
    let rows: Vec<_> = config
        .providers
        .iter()
        .filter(|p| {
            if acp {
                p.kind == ProviderKind::AcpAgent
            } else {
                p.enabled
            }
        })
        .map(|p| {
            format!(
                "{} [{}] enabled={}, model={}, status={}{}",
                p.id,
                p.kind.label(),
                p.enabled,
                p.default_model.as_deref().unwrap_or("(none)"),
                data.statuses
                    .get(&p.id)
                    .map(|s| super::cli_commands::status_label(s, super::now()))
                    .unwrap_or_else(|| if p.enabled {
                        "unknown".into()
                    } else {
                        "disabled".into()
                    }),
                if acp {
                    format!(", command={:?}, args={:?}", p.command, p.args)
                } else {
                    String::new()
                }
            )
        })
        .collect();
    if acp {
        format!(
            "{}\nmeh --acp serves meh itself as an ACP agent.",
            if rows.is_empty() {
                "No ACP agents configured. Use /login → ACP.".into()
            } else {
                rows.join("\n")
            }
        )
    } else {
        format!(
            "{}\nUsage: /agents run <provider-id>[:<model>] <prompt>",
            if rows.is_empty() {
                "No enabled providers available as subagents. Use /login.".into()
            } else {
                rows.join("\n")
            }
        )
    }
}
pub(super) fn goals(goals: &[meh_core::GoalState]) -> String {
    if goals.is_empty() {
        return "No saved goals for this project.".into();
    }
    goals
        .iter()
        .map(|g| {
            format!(
                "{}: {:?} — {} | verification: {} | updated: {}",
                g.id,
                g.phase,
                g.objective,
                g.verification_cmd.as_deref().unwrap_or("(none)"),
                g.updated_at_unix
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Session token totals and cost for `/status`, copied from the history store.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct SessionUsage {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_usd: f64,
    pub plan_covered_requests: u64,
}

/// Plain-data inputs for the `/status` card. The runtime gathers these; [`status_card`] only formats.
#[derive(Debug, Clone)]
pub(super) struct StatusInput {
    /// Active `provider:model`, or `None` when no model is selected.
    pub model: Option<String>,
    /// Permission mode display name, such as `Ask Me`.
    pub permission_mode: String,
    /// Per-tool, external and ACP permission overrides in effect.
    pub permission_overrides: usize,
    /// Canonical reasoning effort (`auto`, `low`, ...).
    pub effort: String,
    /// Canonical `general.cli_tool_mode` (`native`, `hybrid`, `meh_only`).
    pub cli_tool_mode: String,
    pub cwd: String,
    /// `None` when the working directory is not inside a git repository.
    pub git: Option<meh_tui::git_info::GitInfo>,
    /// `None` when the history store could not be read.
    pub session: Option<SessionUsage>,
    /// Configured MCP server names; `None` when the MCP configuration failed to load.
    pub mcp_servers: Option<Vec<String>>,
    /// Connected MCP tool count; `None` while the conversation is busy.
    pub mcp_tools: Option<usize>,
    /// Number of discovered skills.
    pub skills: usize,
    /// Latest quota snapshots from the dashboard data.
    pub usage: Vec<meh_core::usage::UsageSnapshot>,
    pub now_unix: i64,
    pub utc_offset_secs: i32,
}

const STATUS_LABEL_WIDTH: usize = 12;

/// Formats the `/status` card: one aligned `label value` row per line.
pub(super) fn status_card(input: &StatusInput) -> String {
    let mut rows: Vec<(&str, String)> = vec![
        (
            "Model",
            input
                .model
                .clone()
                .unwrap_or_else(|| "none — use /model".into()),
        ),
        ("Permissions", permissions_line(input)),
        ("Effort", input.effort.clone()),
        ("CLI tools", input.cli_tool_mode.clone()),
        ("Workspace", input.cwd.clone()),
        ("Git", git_line(input.git.as_ref())),
        ("Session", session_line(input.session.as_ref())),
        ("MCP", mcp_line(input)),
        ("Skills", format!("{} loaded", input.skills)),
    ];
    let mut quota = input
        .usage
        .iter()
        .map(|snapshot| quota_line(snapshot, input.now_unix, input.utc_offset_secs))
        .collect::<Vec<_>>();
    if quota.is_empty() {
        quota.push("no usage data yet".into());
    }
    rows.extend(
        quota
            .into_iter()
            .enumerate()
            .map(|(index, line)| (if index == 0 { "Quota" } else { "" }, line)),
    );
    rows.iter()
        .map(|(label, value)| format!("{label:<STATUS_LABEL_WIDTH$}{value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn permissions_line(input: &StatusInput) -> String {
    match input.permission_overrides {
        0 => input.permission_mode.clone(),
        1 => format!("{} · 1 override", input.permission_mode),
        n => format!("{} · {n} overrides", input.permission_mode),
    }
}

fn git_line(git: Option<&meh_tui::git_info::GitInfo>) -> String {
    match git {
        Some(info) => format!(
            "{} · {} changed",
            info.branch.as_deref().unwrap_or("detached"),
            info.dirty_count
        ),
        None => "not a git repo".into(),
    }
}

fn session_line(session: Option<&SessionUsage>) -> String {
    let Some(session) = session else {
        return "unavailable".into();
    };
    if session.requests == 0 {
        return "no turns yet".into();
    }
    let cost = if session.estimated_cost_usd > 0.0 {
        format!("est. ${:.4}", session.estimated_cost_usd)
    } else if session.plan_covered_requests > 0 {
        "plan-covered".into()
    } else {
        "est. $0.0000".into()
    };
    format!(
        "{} in · {} out · {} turns · {cost}",
        status_count(session.input_tokens),
        status_count(session.output_tokens),
        session.requests
    )
}

fn mcp_line(input: &StatusInput) -> String {
    let Some(servers) = &input.mcp_servers else {
        return "unavailable".into();
    };
    let configured = if servers.is_empty() {
        "none configured".into()
    } else {
        format!("{} configured: {}", servers.len(), servers.join(", "))
    };
    match input.mcp_tools {
        Some(tools) => format!("{configured} · {tools} tools connected"),
        None => format!("{configured} · tools busy"),
    }
}

/// One quota row for a provider: its most-used window, plus when that window resets.
fn quota_line(snapshot: &meh_core::usage::UsageSnapshot, now_unix: i64, offset: i32) -> String {
    let busiest = snapshot
        .windows
        .iter()
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent));
    let Some(window) = busiest else {
        return format!("{} no quota windows reported", snapshot.provider_id);
    };
    let label = match window.kind {
        meh_core::usage::QuotaWindowKind::Custom => window.label.as_str(),
        kind => kind.label(),
    };
    let mut line = format!(
        "{} {:.0}% ({label})",
        snapshot.provider_id, window.used_percent
    );
    if let Some(reset_at) = window.reset_at_unix {
        let eta = meh_core::usage::format_reset_eta(reset_at, now_unix, offset);
        if eta == "resetting…" {
            line.push_str(" · resetting…");
        } else {
            line.push_str(&format!(" · resets in {eta}"));
        }
    } else if let Some(remaining) = window.remaining_secs {
        line.push_str(&format!(
            " · resets in {}",
            meh_core::usage::format_duration_compact(remaining)
        ));
    }
    line
}

fn status_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=999_999 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn user(text: &str) -> ConversationMessage {
        ConversationMessage::User { text: text.into() }
    }
    #[test]
    fn compaction_preserves_boundaries_and_caps_summary() {
        let short = vec![user("hello")];
        assert_eq!(compact_messages(short.clone(), 8), (short, 0));
        let mut messages = vec![
            user(&"x".repeat(5000)),
            ConversationMessage::Assistant {
                text: "calling".into(),
                tool_calls: vec![],
            },
            ConversationMessage::ToolResult {
                tool_call_id: "a".into(),
                content: "result".into(),
                is_error: false,
            },
        ];
        messages.extend((0..9).map(|_| user("next")));
        let (result, removed) = compact_messages(messages, 9);
        assert_eq!(removed, 2);
        assert!(
            matches!(&result[0], ConversationMessage::User { text } if text.starts_with("[Compacted summary of 3 earlier messages]") && text.chars().count() <= 2000)
        );
        assert!(matches!(&result[1], ConversationMessage::User { .. }));
    }
    #[test]
    fn formatters_and_redaction() {
        assert_eq!(skills(&Default::default()), "No skills found.");
        assert!(goals(&[]).contains("No saved goals"));
        let goal = meh_core::GoalState::new("objective", 42);
        assert!(goals(&[goal]).contains("objective"));
        let config = AppConfig::default();
        let data = DashboardData::default();
        assert!(providers(&config, &data, true).contains("meh --acp"));
        assert!(providers(&config, &data, false).contains("/agents run"));
    }
    #[test]
    fn mcp_report_redacts_secrets_and_lists_tools() {
        use meh_protocol::mcp::ServerConfig;
        let servers = [
            (
                "local".to_string(),
                ServerConfig::Stdio {
                    command: "srv".into(),
                    args: vec!["--token".into(), "argsecret".into()],
                    env: [("API_KEY".into(), "envsecret".into())].into(),
                },
            ),
            (
                "remote".to_string(),
                ServerConfig::HttpWithHeaders {
                    url: "https://user:pw@example.com/mcp?key=querysecret".into(),
                    headers: [("Authorization".into(), "Bearer headersecret".into())].into(),
                },
            ),
        ]
        .into();
        let text = mcp_report(&servers, &["read_docs".into()]);
        for secret in [
            "argsecret",
            "envsecret",
            "querysecret",
            "headersecret",
            "user:pw",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(text.contains("API_KEY"));
        assert!(text.contains("Authorization: [redacted]"));
        assert!(text.contains("Connected tools (1): read_docs"));
        assert!(mcp_report(&Default::default(), &[]).contains("No MCP servers configured."));
    }
    #[test]
    fn acp_and_agent_listings_show_configured_providers() {
        let mut config = AppConfig::default();
        config.providers.push(ProviderConfig {
            id: "agent".into(),
            display_name: "agent".into(),
            kind: ProviderKind::AcpAgent,
            enabled: true,
            base_url: None,
            default_model: None,
            command: Some("my-agent".into()),
            args: vec!["--acp".into()],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        let mut data = DashboardData::default();
        data.statuses.insert("agent".into(), ProviderStatus::Ready);
        let acp = providers(&config, &data, true);
        assert!(acp.contains("agent [ACP"), "{acp}");
        assert!(acp.contains("status=ready"));
        assert!(acp.contains("my-agent"));
        let agents = providers(&config, &data, false);
        assert!(agents.contains("agent ["));
        assert!(agents.contains("Usage: /agents run"));
        assert!(providers(&AppConfig::default(), &data, false).contains("No enabled providers"));
    }
    #[test]
    fn context_reports_prompt_size_history_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mut runner =
            ConversationRunner::new_with_resolved_mcp(&AppConfig::default(), dir.path(), &[], None)
                .unwrap();
        runner.system_prompt = Some("x".repeat(400));
        runner.history.insert(
            ("p".into(), "m".into()),
            vec![
                ConversationMessage::User { text: "a".into() },
                ConversationMessage::User { text: "b".into() },
            ],
        );
        let text = context(&Default::default(), &runner, "plan");
        assert!(
            text.contains("System prompt: 400 bytes (~100 tokens)"),
            "{text}"
        );
        assert!(text.contains("Conversation threads: 1; messages: 2"));
        assert!(text.contains("Connected MCP tools: 0"));
        assert!(text.contains("Permission mode: plan"));
    }

    fn status_input() -> StatusInput {
        let now = 1_800_000_000;
        StatusInput {
            model: Some("codex:gpt-5".into()),
            permission_mode: "Ask Me".into(),
            permission_overrides: 2,
            effort: "high".into(),
            cli_tool_mode: "hybrid".into(),
            cwd: "/work/project".into(),
            git: Some(meh_tui::git_info::GitInfo {
                branch: Some("main".into()),
                dirty_count: 3,
            }),
            session: Some(SessionUsage {
                requests: 4,
                input_tokens: 12_300,
                output_tokens: 4_500,
                estimated_cost_usd: 0.0123,
                plan_covered_requests: 0,
            }),
            mcp_servers: Some(vec!["fs".into(), "web".into()]),
            mcp_tools: Some(7),
            skills: 5,
            usage: vec![meh_core::usage::UsageSnapshot {
                provider_id: "codex".into(),
                captured_at_unix: now,
                windows: vec![
                    meh_core::usage::QuotaWindow {
                        kind: meh_core::usage::QuotaWindowKind::Weekly1w,
                        label: "1w".into(),
                        used_percent: 10.0,
                        remaining_secs: None,
                        reset_at_unix: None,
                    },
                    meh_core::usage::QuotaWindow {
                        kind: meh_core::usage::QuotaWindowKind::Session5h,
                        label: "5h".into(),
                        used_percent: 42.4,
                        remaining_secs: None,
                        reset_at_unix: Some(now + 2 * 3600 + 19 * 60),
                    },
                ],
                reset_tickets: vec![],
                source_note: None,
            }],
            now_unix: now,
            utc_offset_secs: 0,
        }
    }

    /// True when the text has a run of 4+ digits directly followed by `s` (raw seconds).
    fn has_raw_seconds(text: &str) -> bool {
        let mut digits = 0;
        for byte in text.bytes() {
            if byte == b's' && digits >= 4 {
                return true;
            }
            digits = if byte.is_ascii_digit() { digits + 1 } else { 0 };
        }
        false
    }

    #[test]
    fn status_card_lists_every_section_in_order() {
        let card = status_card(&status_input());
        let labels: Vec<&str> = card
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        for expected in [
            "Model",
            "Permissions",
            "Effort",
            "CLI",
            "Workspace",
            "Git",
            "Session",
            "MCP",
            "Skills",
            "Quota",
        ] {
            assert!(labels.contains(&expected), "{expected}: {card}");
        }
        assert!(card.contains("Model       codex:gpt-5"), "{card}");
        assert!(card.contains("Permissions Ask Me · 2 overrides"), "{card}");
        assert!(card.contains("Effort      high"), "{card}");
        assert!(card.contains("CLI tools   hybrid"), "{card}");
        assert!(card.contains("Git         main · 3 changed"), "{card}");
        assert!(
            card.contains("Session     12.3k in · 4.5k out · 4 turns · est. $0.0123"),
            "{card}"
        );
        assert!(card.contains("MCP         2 configured: fs, web · 7 tools connected"));
        assert!(card.contains("Skills      5 loaded"), "{card}");
        assert!(
            card.contains("Quota       codex 42% (5h Window) · resets in 2h 19m · 10:19"),
            "{card}"
        );
        assert!(!has_raw_seconds(&card), "{card}");
    }

    #[test]
    fn status_card_marks_busy_and_empty_sections() {
        let mut input = status_input();
        input.model = None;
        input.permission_overrides = 0;
        input.git = None;
        input.session = Some(SessionUsage::default());
        input.mcp_servers = Some(vec![]);
        input.mcp_tools = None;
        input.usage.clear();
        let card = status_card(&input);
        assert!(card.contains("none — use /model"), "{card}");
        assert!(card.contains("Permissions Ask Me\n"), "{card}");
        assert!(card.contains("not a git repo"), "{card}");
        assert!(card.contains("no turns yet"), "{card}");
        assert!(card.contains("none configured · tools busy"), "{card}");
        assert!(card.contains("Quota       no usage data yet"), "{card}");

        input.session = None;
        input.mcp_servers = None;
        let card = status_card(&input);
        assert!(card.contains("Session     unavailable"), "{card}");
        assert!(card.contains("MCP         unavailable"), "{card}");
    }

    #[test]
    fn status_card_reports_plan_covered_and_reset_states() {
        let mut input = status_input();
        input.session = Some(SessionUsage {
            requests: 2,
            plan_covered_requests: 2,
            ..SessionUsage::default()
        });
        input.usage[0].windows[1].reset_at_unix = Some(input.now_unix - 5);
        let card = status_card(&input);
        assert!(card.contains("· plan-covered"), "{card}");
        assert!(
            card.contains("codex 42% (5h Window) · resetting…"),
            "{card}"
        );
    }
}
