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
}
