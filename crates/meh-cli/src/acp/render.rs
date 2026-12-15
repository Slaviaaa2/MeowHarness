//! How meh's work looks in an ACP client: prompt flattening, tool-call cards with diffs,
//! `todo_write` plans, and history replay for `session/load`.
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, Diff, EmbeddedResourceResource, Plan, PlanEntry, PlanEntryPriority,
    PlanEntryStatus, SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolCallLocation,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use meh_orchestrator::tools::{TodoItem, TodoStatus};
use meh_providers::ConversationMessage;
use std::path::{Path, PathBuf};

/// Tool output shown inside a client's tool card.
const TOOL_OUTPUT_PREVIEW_CHARS: usize = 4_000;
/// Files larger than this are not shown as diffs.
const DIFF_MAX_BYTES: u64 = 512 * 1024;
/// Session titles derived from the first request are cut to this many characters.
const TITLE_CHARS: usize = 80;

/// Wrapper T3 Code puts around its orchestration instructions in a user prompt.
const T3_INSTRUCTIONS: (&str, &str) = (
    "<t3_code_orchestration_instructions>",
    "</t3_code_orchestration_instructions>",
);
const T3_REQUEST: (&str, &str) = ("<user_request>", "</user_request>");

/// Flatten an ACP prompt into text. Text, resource links and embedded text resources are
/// kept; media the models here cannot see is replaced by a note instead of failing the turn.
pub(super) fn prompt_text(blocks: Vec<ContentBlock>) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(text) => parts.push(text.text),
            ContentBlock::ResourceLink(link) => {
                let target = link
                    .uri
                    .strip_prefix("file://")
                    .map(str::to_string)
                    .unwrap_or(link.uri);
                parts.push(format!("[Attached: {} ({target})]", link.name))
            }
            ContentBlock::Resource(resource) => match resource.resource {
                EmbeddedResourceResource::TextResourceContents(file) => parts.push(format!(
                    "<file uri=\"{}\">\n{}\n</file>",
                    file.uri, file.text
                )),
                _ => parts.push("[A binary attachment was omitted: it cannot be read here.]".into()),
            },
            ContentBlock::Image(_) => parts.push(
                "[An image was attached, but this model cannot see images. Ask the user to describe it or give its file path.]"
                    .into(),
            ),
            _ => parts.push("[An attachment of an unsupported type was omitted.]".into()),
        }
    }
    parts.join("\n")
}

/// Split client instructions that arrive inside the prompt (T3 Code wraps them around the
/// first request) from the user's actual request.
pub(super) fn split_client_instructions(prompt: &str) -> (Option<String>, String) {
    let trimmed = prompt.trim_start();
    let Some(rest) = trimmed.strip_prefix(T3_INSTRUCTIONS.0) else {
        return (None, prompt.to_string());
    };
    let Some(end) = rest.find(T3_INSTRUCTIONS.1) else {
        return (None, prompt.to_string());
    };
    let instructions = rest[..end].trim().to_string();
    let remainder = rest[end + T3_INSTRUCTIONS.1.len()..].trim();
    let request = remainder
        .strip_prefix(T3_REQUEST.0)
        .and_then(|r| r.strip_suffix(T3_REQUEST.1))
        .unwrap_or(remainder)
        .trim()
        .to_string();
    ((!instructions.is_empty()).then_some(instructions), request)
}

/// Session title from the user's first request.
pub(super) fn title_from(request: &str) -> Option<String> {
    let line = request.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut title: String = line.chars().take(TITLE_CHARS).collect();
    if title.chars().count() < line.chars().count() {
        title.push('…');
    }
    Some(title)
}

/// ACP tool kind of a meh or MCP tool, used for client icons and permission policies.
pub(super) fn tool_kind(name: &str) -> ToolKind {
    match name {
        "read_file" => ToolKind::Read,
        "write_file" | "edit_file" | "update_ui_style" => ToolKind::Edit,
        "glob" | "grep" | "web_search" | "remote_list" => ToolKind::Search,
        "shell" | "remote_exec" | "manage_shell" => ToolKind::Execute,
        "todo_write" => ToolKind::Think,
        n if n.contains("fetch") => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

fn arg<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("");
    let mut out: String = line.chars().take(max).collect();
    if out.chars().count() < line.chars().count() || text.lines().nth(1).is_some() {
        out.push('…');
    }
    out
}

/// Card title, such as `Read src/lib.rs` or `cargo test`.
pub(super) fn tool_title(name: &str, args: &serde_json::Value) -> String {
    let path = arg(args, "path");
    match name {
        "read_file" => match (path, args.get("offset").and_then(|v| v.as_u64())) {
            (Some(path), Some(offset)) => format!("Read {path} (from line {offset})"),
            (Some(path), None) => format!("Read {path}"),
            _ => "Read file".into(),
        },
        "write_file" => format!("Write {}", path.unwrap_or("file")),
        "edit_file" => format!("Edit {}", path.unwrap_or("file")),
        "glob" => format!("Find {}", arg(args, "pattern").unwrap_or("files")),
        "grep" => {
            let pattern = arg(args, "pattern")
                .or_else(|| arg(args, "needle"))
                .unwrap_or("");
            match path.or_else(|| arg(args, "directory")) {
                Some(dir) if dir != "." => format!("Search `{pattern}` in {dir}"),
                _ => format!("Search `{pattern}`"),
            }
        }
        "shell" => first_line(arg(args, "command").unwrap_or("shell"), 120),
        "manage_shell" => format!(
            "Shell {} {}",
            arg(args, "action").unwrap_or(""),
            arg(args, "id").unwrap_or("")
        )
        .trim()
        .to_string(),
        "web_search" => format!("Web search: {}", arg(args, "query").unwrap_or("")),
        "remote_exec" => format!(
            "{}: {}",
            arg(args, "remote_id").unwrap_or("remote"),
            first_line(arg(args, "command").unwrap_or(""), 100)
        ),
        "spawn_subagent" => format!(
            "Subagent: {}",
            first_line(arg(args, "prompt").unwrap_or(""), 80)
        ),
        "todo_write" => "Update plan".into(),
        other => other.to_string(),
    }
}

/// Absolute path a tool argument refers to.
pub(super) fn absolute(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn locations(name: &str, args: &serde_json::Value, cwd: &Path) -> Vec<ToolCallLocation> {
    let Some(path) = arg(args, "path") else {
        return Vec::new();
    };
    if !matches!(name, "read_file" | "write_file" | "edit_file" | "grep") {
        return Vec::new();
    }
    let mut location = ToolCallLocation::new(absolute(cwd, path));
    if let Some(line) = args.get("offset").and_then(|v| v.as_u64()) {
        location = location.line(u32::try_from(line).ok());
    }
    vec![location]
}

/// `session/update` announcing a tool call.
pub(super) fn tool_started(
    id: &str,
    name: &str,
    args: &serde_json::Value,
    cwd: &Path,
) -> SessionUpdate {
    SessionUpdate::ToolCall(
        ToolCall::new(id.to_string(), tool_title(name, args))
            .kind(tool_kind(name))
            .status(ToolCallStatus::InProgress)
            .locations(locations(name, args, cwd))
            .raw_input(args.clone()),
    )
}

fn preview(output: &str) -> String {
    let mut preview: String = output.chars().take(TOOL_OUTPUT_PREVIEW_CHARS).collect();
    if preview.len() < output.len() {
        preview.push_str("\n…");
    }
    preview
}

/// `session/update` completing a tool call: a diff for file changes, otherwise an output
/// preview (file reads show none; the client links the file instead).
pub(super) fn tool_finished(
    id: &str,
    name: &str,
    output: &str,
    is_error: bool,
    diff: Option<Diff>,
) -> SessionUpdate {
    let status = if is_error {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let mut fields = ToolCallUpdateFields::new().status(status);
    let content: Option<ToolCallContent> = match diff {
        Some(diff) if !is_error => Some(diff.into()),
        _ if !is_error && name == "read_file" => None,
        _ if output.is_empty() => None,
        _ => Some(ContentBlock::Text(TextContent::new(preview(output))).into()),
    };
    if let Some(content) = content {
        fields = fields.content(vec![content]);
    }
    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id.to_string(), fields))
}

/// Close a tool call whose end was never reported (native agents only report starts).
pub(super) fn tool_closed(id: &str, cancelled: bool) -> SessionUpdate {
    let status = if cancelled {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        id.to_string(),
        ToolCallUpdateFields::new().status(status),
    ))
}

/// The permission card for a tool call, with the proposed diff for file changes.
pub(super) fn permission_card(
    id: &str,
    title: &str,
    name: Option<&str>,
    arguments: &str,
    diff: Option<Diff>,
) -> ToolCallUpdate {
    let raw_input = serde_json::from_str(arguments)
        .unwrap_or_else(|_| serde_json::Value::String(arguments.to_string()));
    let mut fields = ToolCallUpdateFields::new()
        .title(title.to_string())
        .raw_input(raw_input);
    if let Some(name) = name {
        fields = fields.kind(tool_kind(name));
    }
    if let Some(diff) = diff {
        fields = fields.content(vec![diff.into()]);
    }
    ToolCallUpdate::new(id.to_string(), fields)
}

/// Current text of a file, when it is small UTF-8 text (or absent: `Some(None)`).
pub(super) fn snapshot(path: &Path) -> Option<Option<String>> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= DIFF_MAX_BYTES => {
            std::fs::read_to_string(path).ok().map(Some)
        }
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// The change a `write_file`/`edit_file` call would make, computed without touching disk.
pub(super) fn proposed_diff(name: &str, args: &serde_json::Value, cwd: &Path) -> Option<Diff> {
    let path = absolute(cwd, arg(args, "path")?);
    let before = snapshot(&path)?;
    let after = match name {
        "write_file" => arg(args, "content")?.to_string(),
        "edit_file" => {
            let text = before.as_ref()?;
            let (old, new) = (arg(args, "old")?, arg(args, "new")?);
            if !text.contains(old) {
                return None;
            }
            if args.get("replace_all").and_then(|v| v.as_bool()) == Some(true) {
                text.replace(old, new)
            } else {
                text.replacen(old, new, 1)
            }
        }
        _ => return None,
    };
    Some(Diff::new(path, after).old_text(before))
}

/// The `todo_write` checklist as an ACP plan.
pub(super) fn plan(todos: &[TodoItem]) -> SessionUpdate {
    SessionUpdate::Plan(Plan::new(
        todos
            .iter()
            .map(|todo| {
                PlanEntry::new(
                    todo.content.clone(),
                    PlanEntryPriority::Medium,
                    match todo.status {
                        TodoStatus::Pending => PlanEntryStatus::Pending,
                        TodoStatus::InProgress => PlanEntryStatus::InProgress,
                        TodoStatus::Completed => PlanEntryStatus::Completed,
                    },
                )
            })
            .collect(),
    ))
}

fn text_chunk(text: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
}

/// Replay a stored conversation as the updates that originally showed it.
pub(super) fn replay(history: &[ConversationMessage], cwd: &Path) -> Vec<SessionUpdate> {
    let mut updates = Vec::new();
    let mut calls: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for message in history {
        match message {
            ConversationMessage::User { text } => {
                let text = text
                    .strip_prefix(meh_orchestrator::context::DROPPED_NOTE)
                    .unwrap_or(text)
                    .trim_start();
                updates.push(SessionUpdate::UserMessageChunk(text_chunk(text)));
            }
            ConversationMessage::Assistant {
                text, tool_calls, ..
            } => {
                if !text.is_empty() {
                    updates.push(SessionUpdate::AgentMessageChunk(text_chunk(text)));
                }
                for call in tool_calls {
                    if call.name == "todo_write" {
                        continue;
                    }
                    let args: serde_json::Value =
                        serde_json::from_str(&call.arguments).unwrap_or_default();
                    calls.insert(&call.id, &call.name);
                    updates.push(tool_started(&call.id, &call.name, &args, cwd));
                }
            }
            ConversationMessage::ToolResult {
                tool_call_id,
                content,
                is_error,
            } => {
                if let Some(name) = calls.get(tool_call_id.as_str()) {
                    updates.push(tool_finished(tool_call_id, name, content, *is_error, None));
                }
            }
        }
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{ResourceLink, TextResourceContents};

    #[test]
    fn prompt_flattens_text_links_and_resources_and_tolerates_images() {
        let text = prompt_text(vec![
            ContentBlock::Text(TextContent::new("fix this")),
            ContentBlock::ResourceLink(ResourceLink::new("main.rs", "file:///w/main.rs")),
            ContentBlock::Resource(agent_client_protocol::v1::schema::EmbeddedResource::new(
                EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(
                    "fn main() {}",
                    "file:///w/lib.rs",
                )),
            )),
            ContentBlock::Image(agent_client_protocol::v1::schema::ImageContent::new(
                "AAAA",
                "image/png",
            )),
        ]);
        assert_eq!(
            text,
            "fix this\n[Attached: main.rs (/w/main.rs)]\n<file uri=\"file:///w/lib.rs\">\nfn main() {}\n</file>\n[An image was attached, but this model cannot see images. Ask the user to describe it or give its file path.]"
        );
    }

    #[test]
    fn t3_instructions_are_split_from_the_request() {
        let prompt = "<t3_code_orchestration_instructions>## T3 Code orchestration\nUse tools.</t3_code_orchestration_instructions>\n\n<user_request>\nfix the bug\n</user_request>";
        let (instructions, request) = split_client_instructions(prompt);
        assert_eq!(
            instructions.as_deref(),
            Some("## T3 Code orchestration\nUse tools.")
        );
        assert_eq!(request, "fix the bug");
        assert_eq!(
            split_client_instructions("plain request"),
            (None, "plain request".to_string())
        );
        assert_eq!(
            title_from("\n  fix the bug\nmore").as_deref(),
            Some("fix the bug")
        );
    }

    #[test]
    fn tool_cards_carry_kind_title_location_status_and_diffs() {
        let args = serde_json::json!({"path": "src/lib.rs", "offset": 5});
        let SessionUpdate::ToolCall(call) =
            tool_started("c1", "read_file", &args, Path::new("/work"))
        else {
            panic!("expected a tool call");
        };
        assert_eq!(call.kind, ToolKind::Read);
        assert_eq!(call.title, "Read src/lib.rs (from line 5)");
        assert_eq!(call.status, ToolCallStatus::InProgress);
        assert_eq!(call.locations[0].path, Path::new("/work/src/lib.rs"));
        assert_eq!(call.locations[0].line, Some(5));
        let SessionUpdate::ToolCallUpdate(update) =
            tool_finished("c1", "shell", &"x".repeat(5000), true, None)
        else {
            panic!("expected an update");
        };
        assert_eq!(update.fields.status, Some(ToolCallStatus::Failed));
        assert_eq!(update.fields.content.unwrap().len(), 1);
        let SessionUpdate::ToolCallUpdate(read) =
            tool_finished("c1", "read_file", "text", false, None)
        else {
            panic!()
        };
        assert!(read.fields.content.is_none());
        assert_eq!(
            tool_title("shell", &serde_json::json!({"command": "cargo test\necho"})),
            "cargo test…"
        );
        assert_eq!(
            tool_title(
                "grep",
                &serde_json::json!({"pattern": "fn main", "path": "src"})
            ),
            "Search `fn main` in src"
        );
    }

    #[test]
    fn proposed_edit_diff_is_computed_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let diff = proposed_diff(
            "edit_file",
            &serde_json::json!({"path": "a.txt", "old": "two", "new": "2"}),
            dir.path(),
        )
        .unwrap();
        assert_eq!(diff.old_text.as_deref(), Some("one\ntwo\n"));
        assert_eq!(diff.new_text, "one\n2\n");
        let created = proposed_diff(
            "write_file",
            &serde_json::json!({"path": "new.txt", "content": "hi"}),
            dir.path(),
        )
        .unwrap();
        assert_eq!(created.old_text, None);
        assert!(proposed_diff(
            "edit_file",
            &serde_json::json!({"path": "a.txt", "old": "absent", "new": "x"}),
            dir.path()
        )
        .is_none());
    }

    #[test]
    fn replay_shows_messages_and_tool_cards() {
        let history = vec![
            ConversationMessage::User {
                text: format!("{}\n\nhello", meh_orchestrator::context::DROPPED_NOTE),
            },
            ConversationMessage::Assistant {
                text: "Looking.".into(),
                tool_calls: vec![
                    meh_providers::ToolCall {
                        id: "c1".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"a"}"#.into(),
                    },
                    meh_providers::ToolCall {
                        id: "c2".into(),
                        name: "todo_write".into(),
                        arguments: r#"{"todos":[]}"#.into(),
                    },
                ],
                provider_items: vec![],
            },
            ConversationMessage::ToolResult {
                tool_call_id: "c1".into(),
                content: "text".into(),
                is_error: false,
            },
            ConversationMessage::ToolResult {
                tool_call_id: "c2".into(),
                content: "ok".into(),
                is_error: false,
            },
        ];
        let updates = replay(&history, Path::new("/w"));
        assert_eq!(updates.len(), 4);
        let SessionUpdate::UserMessageChunk(chunk) = &updates[0] else {
            panic!()
        };
        assert!(matches!(&chunk.content, ContentBlock::Text(t) if t.text == "hello"));
        assert!(matches!(&updates[1], SessionUpdate::AgentMessageChunk(_)));
        assert!(matches!(&updates[2], SessionUpdate::ToolCall(_)));
        assert!(matches!(&updates[3], SessionUpdate::ToolCallUpdate(_)));
    }
}
