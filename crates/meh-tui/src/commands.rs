/// Metadata for a built-in interactive slash command.
#[derive(Debug, Clone)]
pub struct SlashCommandDef {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
}

/// A built-in command token and its unparsed argument tail.
#[derive(Debug, Clone)]
pub struct ParsedCommand {
    pub definition: &'static SlashCommandDef,
    pub args: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCommand {
    pub query: String,
    pub provider: Option<String>,
    pub max_results: Option<usize>,
    pub language: Option<String>,
    pub time_range: Option<String>,
    pub include_raw_content: bool,
}

/// Destination selected by `/copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyTarget {
    LastReply,
    LastCode,
    All,
}
/// Parse `/copy` arguments, defaulting to the last reply.
pub fn parse_copy_target(args: &str) -> Result<CopyTarget, String> {
    match args.trim() {
        "" => Ok(CopyTarget::LastReply),
        "code" => Ok(CopyTarget::LastCode),
        "all" => Ok(CopyTarget::All),
        _ => Err("Usage: /copy [code|all]".into()),
    }
}

pub fn parse_search_args(args: &str) -> Result<SearchCommand, String> {
    let mut words = args.split_whitespace().peekable();
    let (mut provider, mut max_results, mut language, mut time_range, mut raw) =
        (None, None, None, None, false);
    let mut query = Vec::new();
    while let Some(word) = words.next() {
        let target = match word {
            "--provider" | "-p" => 0,
            "--max" | "-n" => 1,
            "--lang" => 2,
            "--time" => 3,
            "--raw" => {
                raw = true;
                continue;
            }
            _ if word.starts_with('-') => return Err(format!("Unknown search option: {word}")),
            _ => {
                query.push(word);
                query.extend(words);
                break;
            }
        };
        let value = words
            .next()
            .ok_or_else(|| format!("Missing value for {word}"))?;
        match target {
            0 => {
                if ![
                    "auto",
                    "rustxng",
                    "tavily",
                    "brave",
                    "exa",
                    "searxng",
                    "duckduckgo",
                ]
                .contains(&value)
                {
                    return Err(format!("Unknown search provider: {value}"));
                }
                provider = Some(value.to_string());
            }
            1 => {
                let n: usize = value
                    .parse()
                    .map_err(|_| "Max results must be 1..=20".to_string())?;
                if !(1..=20).contains(&n) {
                    return Err("Max results must be 1..=20".into());
                }
                max_results = Some(n);
            }
            2 => language = Some(value.to_string()),
            _ => {
                if !["day", "week", "month", "year"].contains(&value) {
                    return Err(format!("Invalid time range: {value}"));
                }
                time_range = Some(value.to_string());
            }
        }
    }
    if query.is_empty() {
        return Err("Usage: /search [options] <query words...>".into());
    }
    Ok(SearchCommand {
        query: query.join(" "),
        provider,
        max_results,
        language,
        time_range,
        include_raw_content: raw,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCommand {
    pub check_only: bool,
    pub confirm_pending: bool,
    pub confirmed: bool,
    pub nightly: bool,
    pub version: Option<String>,
    pub from_source: bool,
    pub with_rustxng: bool,
}

impl UpdateCommand {
    pub fn summary(&self) -> String {
        let target = if let Some(v) = &self.version {
            format!("version {v}")
        } else if self.nightly {
            "nightly (main)".to_string()
        } else {
            "latest stable release".to_string()
        };
        let method = if self.from_source {
            "source build (`cargo install --git`)"
        } else {
            "GitHub Release (SHA-256 verified)"
        };
        let extra = if self.with_rustxng { " + RustXNG" } else { "" };
        format!("{target} via {method}{extra}")
    }
}

pub fn parse_update_args(args: &str) -> Result<UpdateCommand, String> {
    let mut words = args.split_whitespace().peekable();
    if words.peek().is_none() {
        return Ok(UpdateCommand {
            check_only: true,
            confirm_pending: false,
            confirmed: false,
            nightly: false,
            version: None,
            from_source: false,
            with_rustxng: false,
        });
    }
    let mut check_only = false;
    let mut explicit_apply = false;
    let mut confirm_pending = false;
    let mut confirmed = false;
    let mut nightly = false;
    let mut version = None;
    let mut from_source = false;
    let mut with_rustxng = false;

    while let Some(word) = words.next() {
        match word {
            "check" | "--check" => check_only = true,
            "apply" | "install" => explicit_apply = true,
            "confirm" => confirm_pending = true,
            "nightly" | "--nightly" => nightly = true,
            "source" | "--from-source" => from_source = true,
            "--with-rustxng" => with_rustxng = true,
            "--yes" | "-y" => confirmed = true,
            "--version" => {
                let value = words.next().ok_or_else(|| {
                    "Missing tag after --version (e.g. --version v0.1.0)".to_string()
                })?;
                if value.starts_with('-') || value.trim().is_empty() {
                    return Err(format!("Invalid release tag: {value}"));
                }
                version = Some(value.to_string());
            }
            other => {
                return Err(format!(
                    "Unknown /update argument '{other}'. Usage: /update [check|apply|confirm|nightly|source|--version <TAG>|--with-rustxng|--yes]"
                ));
            }
        }
    }
    if confirm_pending {
        if check_only
            || explicit_apply
            || nightly
            || version.is_some()
            || from_source
            || with_rustxng
        {
            return Err("Use `/update confirm` by itself to confirm the pending update.".into());
        }
        return Ok(UpdateCommand {
            check_only: false,
            confirm_pending: true,
            confirmed: true,
            nightly: false,
            version: None,
            from_source: false,
            with_rustxng: false,
        });
    }
    if nightly && version.is_some() {
        return Err("Cannot combine `nightly` and `--version`.".into());
    }
    if check_only && explicit_apply {
        return Err("Cannot combine `check` and `apply`.".into());
    }
    // If only `--check` was given (optionally with `nightly`/`--version`), stay check-only.
    // Any other option (`apply`, `nightly`, `source`, `--version`, `--with-rustxng`, `--yes`) implies apply.
    let final_check_only = check_only;
    Ok(UpdateCommand {
        check_only: final_check_only,
        confirm_pending: false,
        confirmed,
        nightly,
        version,
        from_source,
        with_rustxng,
    })
}

/// Parse a command name or alias without interpreting its command-specific arguments.
pub fn parse(input: &str) -> Option<ParsedCommand> {
    let input = input.trim();
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    let definition = resolve(&input[..end].to_ascii_lowercase())?;
    Some(ParsedCommand {
        definition,
        args: input[end..].trim().to_string(),
    })
}

pub const BUILTIN_COMMANDS: &[SlashCommandDef] = &[
    SlashCommandDef {
        name: "/login",
        aliases: &["/add-provider", "/auth"],
        summary: "Register OpenAI/Anthropic-compat, Claude, ChatGPT OAuth, ACP, or CLI provider",
    },
    SlashCommandDef {
        name: "/providers",
        aliases: &["/p"],
        summary: "List providers vertically with horizontal status and available models",
    },
    SlashCommandDef {
        name: "/connect",
        aliases: &["/conn", "/integrations"],
        summary: "Manage MCP tools, ACP clients, and secure remotes",
    },
    SlashCommandDef {
        name: "/usage",
        aliases: &["/u", "/limits"],
        summary: "Inspect usage and reset logs; record externally used tickets",
    },
    SlashCommandDef {
        name: "/history",
        aliases: &["/stats", "/tokens"],
        summary: "View token usage totals, provider/model breakdowns, and past sessions",
    },
    SlashCommandDef {
        name: "/theme",
        aliases: &["/color"],
        summary: "Customize theme presets, colors, and layout",
    },
    SlashCommandDef {
        name: "/goal",
        aliases: &["/g"],
        summary: "Run autonomous goal loop with verification and rate-limit failover",
    },
    SlashCommandDef {
        name: "/sessions",
        aliases: &["/sess"],
        summary: "Discover and message other currently running meh sessions",
    },
    SlashCommandDef {
        name: "/agents",
        aliases: &["/subagents"],
        summary: "Manage cross-provider subagents and multi-agent pipelines",
    },
    SlashCommandDef { name: "/shells", aliases: &["/sh", "/bg", "/tasks"], summary: "Inspect and manage background shell tasks" },
    SlashCommandDef {
        name: "/skills",
        aliases: &["/sk"],
        summary: "Inspect skills loaded from ~/.agents/, ~/.meh/, and .meh/",
    },
    SlashCommandDef {
        name: "/mcp",
        aliases: &[],
        summary: "Inspect MCP servers and tools",
    },
    SlashCommandDef {
        name: "/acp",
        aliases: &[],
        summary: "Inspect ACP agent connections",
    },
    SlashCommandDef { name: "/model", aliases: &["/m"], summary: "Browse and switch active provider:model with API pricing & specs" },
    SlashCommandDef {
        name: "/effort",
        aliases: &["/thinking"],
        summary: "Inspect or set reasoning effort level (auto | low | medium | high | max)",
    },
    SlashCommandDef {
        name: "/permissions",
        aliases: &["/mode"],
        summary: "Configure tool permissions (Ask Me / Auto Approve / Full Access + Advanced)",
    },
    SlashCommandDef {
        name: "/secrets",
        aliases: &["/secret", "/vault"],
        summary: "Manage temporary & persistent secrets injected without exposing to agents",
    },
    SlashCommandDef {
        name: "/reload",
        aliases: &["/reload-config"],
        summary: "Validate and reload global & project config.toml (use `/reload validate` to check only)",
    },
    SlashCommandDef {
        name: "/compact",
        aliases: &[],
        summary: "Compact conversation history to free context window",
    },
    SlashCommandDef {
        name: "/context",
        aliases: &[],
        summary: "Show loaded MEOW.md / AGENTS.md / skills token breakdown",
    },
    SlashCommandDef {
        name: "/diff",
        aliases: &[],
        summary: "Show the most recent file checkpoint",
    },
    SlashCommandDef {
        name: "/undo",
        aliases: &[],
        summary: "Revert the most recent file checkpoint",
    },
    SlashCommandDef {
        name: "/clear",
        aliases: &[],
        summary: "Clear conversation messages",
    },
    SlashCommandDef {
        name: "/help",
        aliases: &["/?"],
        summary: "Show command reference and keybindings",
    },
    SlashCommandDef {
        name: "/quit",
        aliases: &["/exit", "/q"],
        summary: "Save provider snapshot and exit",
    },
    SlashCommandDef { name: "/config", aliases: &["/settings", "/cfg"], summary: "Inspect and change settings: /config list|get|set|reset|validate" },
    SlashCommandDef { name: "/search", aliases: &["/web", "/ws"], summary: "Search the web (RustXNG first, then Tavily/Brave/Exa/SearXNG/DuckDuckGo fallback)" },
    SlashCommandDef { name: "/update", aliases: &["/upgrade"], summary: "Check for updates or self-update meh: /update [check|apply|nightly|source|confirm]" },
    SlashCommandDef { name: "/copy", aliases: &[], summary: "Copy last reply, last code block, or transcript to clipboard" },
    SlashCommandDef { name: "/status", aliases: &["/cost", "/info"], summary: "Show session status: model, permissions, effort, tokens, cost, git, MCP, quota" },
];

/// Match slash commands and aliases, preferring exact and prefix matches.
pub fn match_commands(prefix: &str) -> Vec<&'static SlashCommandDef> {
    let q = prefix.trim().to_ascii_lowercase();
    let mut hits: Vec<_> = BUILTIN_COMMANDS
        .iter()
        .filter_map(|cmd| {
            let rank = std::iter::once(cmd.name)
                .chain(cmd.aliases.iter().copied())
                .filter_map(|name| match_rank(name, &q))
                .min()?;
            Some((rank, cmd))
        })
        .collect();
    hits.sort_by_key(|(rank, _)| *rank);
    if hits.first().is_some_and(|(rank, _)| *rank <= 1) {
        hits.retain(|(rank, _)| *rank <= 1);
    }
    hits.into_iter().map(|(_, cmd)| cmd).collect()
}

/// Rank a lowercased candidate and query by match quality.
pub(crate) fn match_rank(candidate: &str, query: &str) -> Option<u8> {
    if candidate == query {
        return Some(0);
    }
    if candidate.starts_with(query) {
        return Some(1);
    }
    if candidate.contains(query) {
        return Some(2);
    }

    let mut chars = candidate.chars();
    query
        .chars()
        .all(|needle| chars.any(|ch| ch == needle))
        .then_some(3)
}

pub(crate) fn resolve(input: &str) -> Option<&'static SlashCommandDef> {
    BUILTIN_COMMANDS
        .iter()
        .find(|cmd| cmd.name == input || cmd.aliases.contains(&input))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_core_commands_and_aliases() {
        let hits = match_commands("/pro");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "/providers");

        let usage_hits = match_commands("/limits");
        assert_eq!(usage_hits.len(), 1);
        assert_eq!(usage_hits[0].name, "/usage");

        assert_eq!(match_commands("/thm")[0].name, "/theme");
    }
}
