use crate::{
    commands::{self, match_commands, match_rank},
    dashboard::catalog_models_for_provider,
    ConnectSnapshot,
};
use meh_config::AppConfig;
use meh_core::{format_context_window, format_model_ref, ModelInfo, PermissionMode};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 4_096;
const MAX_DEPTH: usize = 6;
const MAX_MATCHES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompletionKind {
    Command,
    File,
    Argument,
}

pub(crate) struct Suggestion {
    pub label: String,
    pub summary: String,
    pub append_space: bool,
}

pub(crate) struct Completion {
    pub kind: CompletionKind,
    pub range: Range<usize>,
    pub suggestions: Vec<Suggestion>,
    pub selected: usize,
}

impl Completion {
    pub fn move_selection(&mut self, down: bool) {
        let count = self.suggestions.len();
        self.selected = if down {
            (self.selected + 1) % count
        } else {
            (self.selected + count - 1) % count
        };
    }

    pub fn replacement(&self) -> String {
        let label = &self.suggestions[self.selected].label;
        match self.kind {
            CompletionKind::Command | CompletionKind::Argument => label.clone(),
            CompletionKind::File if needs_quotes(label) => {
                format!("@\"{}\"", label.replace('\\', "\\\\").replace('"', "\\\""))
            }
            CompletionKind::File => format!("@{label}"),
        }
    }

    pub fn should_append_space(&self) -> bool {
        self.suggestions[self.selected].append_space
    }
}

pub(crate) struct CompletionContext<'a> {
    pub config: &'a AppConfig,
    pub models: &'a HashMap<String, Vec<ModelInfo>>,
    pub cwd: &'a Path,
    pub subagents: &'a [meh_core::SubagentRunInfo],
    pub shells: &'a [meh_core::ShellTaskInfo],
    pub connect: &'a ConnectSnapshot,
}

#[derive(Default)]
pub(crate) struct CompletionState {
    pub popup: Option<Completion>,
    files: Option<Vec<String>>,
}

impl CompletionState {
    pub fn close(&mut self) {
        self.popup = None;
        self.files = None;
    }

    pub fn refresh(&mut self, input: &str, cursor: usize, ctx: CompletionContext<'_>) {
        if let Some((range, suggestions)) = argument_suggestions(input, cursor, &ctx) {
            self.files = None;
            self.popup = (!suggestions.is_empty()).then_some(Completion {
                kind: CompletionKind::Argument,
                range,
                suggestions,
                selected: 0,
            });
            return;
        }

        let (kind, range) = match completion_token(input, cursor) {
            Some(token) => token,
            None => {
                self.close();
                return;
            }
        };
        let query = &input[range.start..cursor];
        let suggestions: Vec<_> = match kind {
            CompletionKind::Command => {
                self.files = None;
                match_commands(query)
                    .into_iter()
                    .map(|command| Suggestion {
                        label: command.name.into(),
                        summary: command.summary.into(),
                        append_space: false,
                    })
                    .collect()
            }
            CompletionKind::File => {
                let files = self.files.get_or_insert_with(|| scan_files(ctx.cwd));
                let query = file_query(&query[1..]).to_lowercase();
                let mut hits: Vec<_> = files
                    .iter()
                    .filter_map(|path| {
                        let candidate = path.to_lowercase();
                        let rank = match_rank(&candidate, &query)?;
                        let basename = candidate.rsplit('/').next().unwrap_or(&candidate);
                        let rank = rank.min(match_rank(basename, &query).unwrap_or(rank));
                        Some((rank, path))
                    })
                    .collect();
                hits.sort_unstable();
                hits.into_iter()
                    .take(MAX_MATCHES)
                    .map(|(_, path)| Suggestion {
                        label: path.clone(),
                        summary: String::new(),
                        append_space: false,
                    })
                    .collect()
            }
            CompletionKind::Argument => Vec::new(),
        };
        self.popup = (!suggestions.is_empty()).then_some(Completion {
            kind,
            range,
            suggestions,
            selected: 0,
        });
    }
}

/// Context-aware completions for slash command arguments (`/model`, `/permissions`, `/agents`, etc.).
fn argument_suggestions(
    input: &str,
    cursor: usize,
    ctx: &CompletionContext<'_>,
) -> Option<(Range<usize>, Vec<Suggestion>)> {
    let CompletionContext {
        config,
        models,
        subagents,
        shells,
        connect,
        ..
    } = *ctx;
    let before = &input[..cursor];
    let trimmed_start = before.len() - before.trim_start().len();
    let active = &before[trimmed_start..];
    if !active.starts_with('/') {
        return None;
    }
    let first_ws = active.find(char::is_whitespace)?;
    let cmd_token = &active[..first_ws];
    let cmd = commands::resolve(&cmd_token.to_ascii_lowercase())?;

    // Compute the byte range of the argument token currently at the cursor.
    let token_start = cursor
        - before
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .len();
    let token_end = input[cursor..]
        .find(char::is_whitespace)
        .map_or(input.len(), |idx| cursor + idx);
    let range = token_start..token_end;

    // Do not intercept `@file` completion inside command arguments.
    if input[token_start..cursor].starts_with('@') {
        return None;
    }

    let args_before_token = before[trimmed_start + first_ws..token_start].trim();
    let prev_words: Vec<&str> = args_before_token.split_whitespace().collect();
    let query = &input[token_start..cursor];

    if cmd.name == "/search" {
        // Flags are only parsed before the first query word; stop suggesting once it appears.
        let mut expects_value = false;
        for word in &prev_words {
            if expects_value {
                expects_value = false;
            } else if matches!(
                *word,
                "--provider" | "-p" | "--max" | "-n" | "--lang" | "--time"
            ) {
                expects_value = true;
            } else if !word.starts_with('-') {
                return Some((range, Vec::new()));
            }
        }
        let candidates: Vec<(String, String, bool)> = match prev_words.last().copied() {
            Some("--provider") | Some("-p") => [
                "auto",
                "rustxng",
                "tavily",
                "brave",
                "exa",
                "searxng",
                "duckduckgo",
            ]
            .iter()
            .map(|s| ((*s).into(), "Search provider".into(), true))
            .collect(),
            Some("--time") => ["day", "week", "month", "year"]
                .iter()
                .map(|s| ((*s).into(), "Time range".into(), true))
                .collect(),
            Some("--max") | Some("-n") | Some("--lang") => Vec::new(),
            _ => ["--provider", "--max", "--lang", "--time", "--raw"]
                .iter()
                .map(|s| ((*s).into(), "Search option".into(), true))
                .collect(),
        };
        return Some((range, filter_candidates(candidates, query)));
    }

    let candidates: Vec<(String, String, bool)> = match (cmd.name, prev_words.as_slice()) {
        ("/copy", []) => [
            ("code", "Copy the last fenced code block"),
            ("all", "Copy the whole conversation transcript"),
        ]
        .iter()
        .map(|(s, d)| ((*s).into(), (*d).into(), false))
        .collect(),
        ("/config", []) => ["list", "get", "set", "reset", "validate"]
            .iter()
            .map(|s| {
                (
                    s.to_string(),
                    "Configuration".into(),
                    matches!(*s, "get" | "set" | "reset"),
                )
            })
            .collect(),
        ("/config", [verb]) if matches!(*verb, "get" | "set" | "reset") => {
            meh_config::setting_specs()
                .iter()
                .map(|s| (s.key.to_string(), s.description.to_string(), *verb == "set"))
                .collect()
        }
        ("/config", ["set", key]) => match meh_config::find_setting(key) {
            Some(spec) if spec.key == "general.default_provider" => config
                .providers
                .iter()
                .map(|p| (p.id.clone(), p.display_name.clone(), false))
                .collect(),
            Some(spec) if spec.key == "general.default_model" => {
                model_ref_candidates(config, models, false)
            }
            Some(spec) => spec
                .choices()
                .iter()
                .map(|v| (v.to_string(), "Setting value".into(), false))
                .collect(),
            None => Vec::new(),
        },
        ("/model", []) => model_ref_candidates(config, models, false),
        ("/permissions", []) => PermissionMode::ALL
            .iter()
            .map(|mode| {
                (
                    mode.cli_name().to_string(),
                    format!("{} — {}", mode.display_name(), mode.summary()),
                    false,
                )
            })
            .collect(),
        ("/agents", []) => ["list", "run", "cancel", "show"]
            .iter()
            .map(|s| (s.to_string(), "Subagent command".into(), *s != "list"))
            .collect(),
        ("/agents", ["run"]) => model_ref_candidates(config, models, true),
        ("/agents", [verb @ ("cancel" | "show")]) => subagents
            .iter()
            .filter(|s| *verb == "show" || s.status.is_active())
            .map(|s| (s.id.clone(), s.status.label().into(), false))
            .collect(),
        ("/shells", []) => ["list", "run", "input", "kill"]
            .iter()
            .map(|s| (s.to_string(), "Shell command".into(), *s != "list"))
            .collect(),
        ("/shells", ["input" | "kill"]) => shells
            .iter()
            .filter(|s| s.status.is_active())
            .map(|s| (s.id.clone(), s.status.label(), false))
            .collect(),
        ("/usage", []) => vec![(
            "record-ticket".into(),
            "Record a reset ticket already used outside meh".into(),
            true,
        )],
        ("/usage", [verb]) if verb.eq_ignore_ascii_case("record-ticket") => config
            .providers
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    format!("{} ({})", p.display_name, p.kind.label()),
                    true,
                )
            })
            .collect(),
        ("/skills", []) => vec![(
            "reload".into(),
            "Reload skills and instruction files from disk".into(),
            false,
        )],
        ("/reload", []) => vec![(
            "validate".into(),
            "Validate config.toml files without applying changes".into(),
            false,
        )],
        ("/goal", []) => vec![
            (
                "status".into(),
                "Show saved goals for the current project".into(),
                false,
            ),
            ("resume".into(), "Resume a saved goal by UUID".into(), true),
        ],
        ("/theme", []) => meh_core::ThemePreset::all_named()
            .iter()
            .map(|p| (p.slug().to_string(), p.label().to_string(), false))
            .chain([
                ("set".into(), "Set a theme field".into(), true),
                ("reset".into(), "Reset theme".into(), false),
            ])
            .collect(),
        ("/theme", ["set"]) => meh_core::ThemeConfig::FIELD_NAMES
            .iter()
            .map(|field| ((*field).into(), "Theme field".into(), true))
            .collect(),
        ("/theme", ["set", field]) => {
            let values: Vec<&str> = match *field {
                "appearance" => meh_core::ThemeAppearance::ALL
                    .iter()
                    .map(|v| v.label())
                    .collect(),
                "border_style" => meh_core::BorderStyle::ALL
                    .iter()
                    .map(|v| v.label())
                    .collect(),
                "density" => meh_core::UiDensity::ALL.iter().map(|v| v.label()).collect(),
                "header_style" => meh_core::HeaderStyle::ALL
                    .iter()
                    .map(|v| v.label())
                    .collect(),
                "spinner_style" => meh_core::SpinnerStyle::ALL
                    .iter()
                    .map(|v| v.label())
                    .collect(),
                "show_footer_hints" | "show_timestamps" | "show_token_bar" => vec!["true", "false"],
                field if meh_core::ThemeConfig::HEX_FIELDS.contains(&field) => {
                    vec!["none", "#FFB7C5"]
                }
                _ => vec![],
            };
            values
                .into_iter()
                .map(|v| (v.into(), "Theme value".into(), false))
                .collect()
        }
        ("/connect", words) => connect_candidates(config, connect, words)?,
        ("/effort", []) => meh_core::ReasoningEffort::ALL
            .iter()
            .map(|e| {
                (
                    e.canonical_name().to_string(),
                    e.description().to_string(),
                    false,
                )
            })
            .collect(),
        ("/update", words) => {
            let candidates = [
                ("check", "Check latest release without installing", false),
                (
                    "apply",
                    "Preview and install the latest stable release",
                    false,
                ),
                ("confirm", "Confirm and install the pending update", false),
                (
                    "nightly",
                    "Update to the rolling nightly build from main",
                    false,
                ),
                ("source", "Build and install from Git via cargo", false),
                (
                    "--with-rustxng",
                    "Also refresh the RustXNG search binary",
                    false,
                ),
                ("--yes", "Skip the second confirmation step", false),
            ];
            candidates
                .into_iter()
                .filter(|(label, _, _)| !words.contains(label))
                .map(|(label, summary, space)| (label.to_string(), summary.to_string(), space))
                .collect()
        }
        _ => return None,
    };

    let suggestions = rank_suggestions(candidates, query);
    Some((range, suggestions))
}

/// Candidates for `/connect` after the already-typed `words`.
fn connect_candidates(
    config: &AppConfig,
    connect: &ConnectSnapshot,
    words: &[&str],
) -> Option<Vec<(String, String, bool)>> {
    let fixed = |items: &[(&str, &str, bool)]| {
        items
            .iter()
            .map(|(label, summary, space)| (label.to_string(), summary.to_string(), *space))
            .collect()
    };
    Some(match words {
        [] => fixed(&[
            ("list", "Summarize all connectors", false),
            ("mcp", "MCP tool connectors", true),
            ("app", "Use meh from T3 Code, Zed, OpenCode, Orca…", true),
            ("agent", "External ACP agents meh drives", true),
            ("remote", "SSH/VPS remotes", true),
        ]),
        ["mcp"] => fixed(&[
            ("list", "List MCP servers", false),
            ("add", "Add a curated preset", true),
            ("remove", "Remove a server", true),
        ]),
        ["mcp", "add"] => meh_core::MCP_CONNECTOR_CATALOG
            .iter()
            .map(|e| (e.id.into(), e.description.into(), false))
            .collect(),
        ["mcp", "remove"] => {
            let mut names: Vec<(String, String, bool)> = Vec::new();
            for server in &connect.mcp_servers {
                if !names.iter().any(|(name, _, _)| name == &server.name) {
                    names.push((server.name.clone(), server.scope.label().into(), false));
                }
            }
            names
        }
        ["app"] => fixed(&[
            ("list", "Show app integration status", false),
            ("setup", "Set up an app to use meh", true),
            ("remove", "Remove meh from an app", true),
            ("test", "Test the meh --acp handshake", false),
        ]),
        ["app", "setup" | "remove"] => {
            let removing = words[1] == "remove";
            meh_core::App::ALL
                .iter()
                .filter(|app| !removing || app.settings_path().is_some())
                .map(|app| {
                    (
                        app.id().to_string(),
                        format!("{} ({})", app.display_name(), app.link().label()),
                        false,
                    )
                })
                .collect()
        }
        ["agent"] => fixed(&[
            ("list", "List ACP agents", false),
            ("add", "Add an ACP agent", false),
            ("remove", "Remove an ACP agent", true),
        ]),
        ["agent", "remove"] => connect
            .agents
            .iter()
            .map(|a| (a.id.clone(), a.command.clone(), false))
            .collect(),
        ["remote"] => fixed(&[
            ("list", "List remotes", false),
            ("test", "Test SSH connectivity", true),
            ("remove", "Remove a remote", true),
        ]),
        ["remote", "test" | "remove"] => {
            let remotes = if connect.remotes.is_empty() {
                &config.remotes
            } else {
                &connect.remotes
            };
            remotes
                .iter()
                .map(|r| (r.id.clone(), r.display_target(), false))
                .collect()
        }
        _ => return None,
    })
}

fn filter_candidates(candidates: Vec<(String, String, bool)>, query: &str) -> Vec<Suggestion> {
    candidates
        .into_iter()
        .filter(|(label, _, _)| label.starts_with(query))
        .map(|(label, summary, append_space)| Suggestion {
            label,
            summary,
            append_space,
        })
        .collect()
}

fn model_ref_candidates(
    config: &AppConfig,
    discovered: &HashMap<String, Vec<ModelInfo>>,
    append_space: bool,
) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for provider in config.providers.iter().filter(|p| p.enabled) {
        let models =
            catalog_models_for_provider(provider, discovered.get(&provider.id).map(Vec::as_slice));
        if models.is_empty() && append_space {
            out.push((
                provider.id.clone(),
                format!("{} ({})", provider.display_name, provider.kind.label()),
                true,
            ));
        }
        for model in models {
            let label = format_model_ref(&provider.id, &model.id);
            let mut meta = Vec::new();
            if let Some(pricing) = model.pricing {
                meta.push(pricing.compact_label());
            }
            if let Some(ctx) = model.context_window {
                meta.push(format_context_window(ctx));
            }
            if let Some(name) = &model.display_name {
                meta.push(name.clone());
            } else {
                meta.push(provider.kind.label().to_string());
            }
            out.push((label, meta.join(" · "), append_space));
        }
    }
    out
}

fn rank_suggestions(candidates: Vec<(String, String, bool)>, query: &str) -> Vec<Suggestion> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return candidates
            .into_iter()
            .take(MAX_MATCHES)
            .map(|(label, summary, append_space)| Suggestion {
                label,
                summary,
                append_space,
            })
            .collect();
    }
    let mut hits: Vec<(u8, usize, Suggestion)> = candidates
        .into_iter()
        .enumerate()
        .filter_map(|(idx, (label, summary, append_space))| {
            let lower_label = label.to_ascii_lowercase();
            let mut rank = match_rank(&lower_label, &q);
            // Also allow matching against the bare model ID after `provider:` so typing `sonnet`
            // finds `claude:claude-sonnet-4-6` cleanly.
            if let Some((_, model_tail)) = lower_label.split_once(':') {
                if let Some(tail_rank) = match_rank(model_tail, &q) {
                    rank = Some(rank.map_or(tail_rank, |r| r.min(tail_rank)));
                }
            }
            if rank.is_none() && summary.to_ascii_lowercase().contains(&q) {
                rank = Some(3);
            }
            Some((
                rank?,
                idx,
                Suggestion {
                    label,
                    summary,
                    append_space,
                },
            ))
        })
        .collect();
    hits.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    hits.into_iter()
        .take(MAX_MATCHES)
        .map(|(_, _, s)| s)
        .collect()
}

fn completion_token(input: &str, cursor: usize) -> Option<(CompletionKind, Range<usize>)> {
    let prefix = &input[..cursor];
    for (start, _) in prefix.match_indices("@\"") {
        if start != 0 && !input[..start].ends_with(char::is_whitespace) {
            continue;
        }
        let body = start + 2;
        let end = unescaped_chars(&input[body..])
            .find_map(|(index, ch)| (ch == '"').then_some(body + index + 1))
            .unwrap_or(input.len());
        if cursor <= end {
            return Some((CompletionKind::File, start..end));
        }
    }
    let start = cursor
        - prefix
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .len();
    let query = &input[start..cursor];
    let kind = match query.as_bytes().first() {
        Some(b'/') if input[..start].trim().is_empty() => CompletionKind::Command,
        Some(b'@') => CompletionKind::File,
        _ => return None,
    };
    let end = input[cursor..]
        .find(char::is_whitespace)
        .map_or(input.len(), |index| cursor + index);
    Some((kind, start..end))
}

fn file_query(query: &str) -> String {
    if let Some(quoted) = query.strip_prefix('"') {
        let mut query = String::new();
        let mut chars = quoted.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => query.push(chars.next().unwrap_or('\\')),
                _ => query.push(ch),
            }
        }
        query
    } else {
        query.to_string()
    }
}

fn unescaped_chars(input: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut escaped = false;
    input.char_indices().filter(move |(_, ch)| {
        let was_escaped = escaped;
        escaped = !escaped && *ch == '\\';
        !was_escaped && !escaped
    })
}

fn needs_quotes(path: &str) -> bool {
    path.contains(|ch: char| ch.is_whitespace() || ch == '"' || ch == '\\')
}

fn scan_files(root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let mut directories = VecDeque::from([(PathBuf::from(root), 0)]);
    let mut remaining = MAX_ENTRIES;
    while let Some((directory, depth)) = directories.pop_front() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.take(remaining) {
            remaining -= 1;
            let Ok(entry) = entry else { continue };
            let filename = entry.file_name();
            let Some(name) = filename.to_str() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && depth < MAX_DEPTH {
                if !name.starts_with('.') && !crate::file_mention::is_skipped_dir(name) {
                    directories.push_back((entry.path(), depth + 1));
                }
            } else if kind.is_file() {
                let path = entry.path();
                let relative = path.strip_prefix(root).unwrap_or(&path);
                // Never offer secret-looking files (`.env*`, `*.pem`, `*.key`, …) for attachment.
                if crate::file_mention::is_sensitive_path(relative) {
                    continue;
                }
                if let Some(path) = relative.to_str().filter(|p| !p.contains(char::is_control)) {
                    paths.push(path.replace(std::path::MAIN_SEPARATOR, "/"));
                }
            }
        }
        if remaining == 0 {
            break;
        }
    }
    paths
}
