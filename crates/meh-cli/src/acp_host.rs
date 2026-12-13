//! Pure helpers for `meh --acp`: the provider-grouped model selector, ACP tool-call
//! rendering, and prompt content flattening. Session state lives in `ProtocolHost`.
use agent_client_protocol::v1::schema::{
    ContentBlock, EmbeddedResourceResource, SessionConfigSelectGroup, SessionConfigSelectOption,
    SessionUpdate, TextContent, ToolCall, ToolCallContent, ToolCallLocation, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use std::path::Path;

/// Most model choices offered to a client. T3 Code keeps only the first 256 entries of a
/// model list, so one large catalog (OpenRouter lists 300+) must not crowd out the others.
pub(super) const MODEL_OPTION_BUDGET: usize = 200;
/// Tool output shown inside a client's tool card.
const TOOL_OUTPUT_PREVIEW_CHARS: usize = 4_000;

/// One selectable model of an enabled provider.
#[derive(Clone)]
pub(super) struct ModelEntry {
    pub provider_id: String,
    pub info: meh_core::ModelInfo,
}

/// Split `budget` across lists of the given sizes: equal shares first, then whatever small
/// lists leave unused goes to the larger ones.
fn allocate(sizes: &[usize], budget: usize) -> Vec<usize> {
    let mut granted = vec![0; sizes.len()];
    let mut remaining = budget;
    loop {
        let open: Vec<usize> = (0..sizes.len())
            .filter(|&i| granted[i] < sizes[i])
            .collect();
        if open.is_empty() || remaining == 0 {
            return granted;
        }
        let share = (remaining / open.len()).max(1);
        for i in open {
            let add = share.min(sizes[i] - granted[i]).min(remaining);
            granted[i] += add;
            remaining -= add;
            if remaining == 0 {
                break;
            }
        }
    }
}

/// Provider-grouped model options within [`MODEL_OPTION_BUDGET`]. Every provider keeps a
/// fair share; inside a provider the current model, the provider default, and catalog-known
/// models come first. The current model is always offered.
pub(super) fn model_groups(
    entries: &[ModelEntry],
    providers: &[(String, String, Option<String>)],
    current_provider: &str,
    current_model: &str,
) -> Vec<SessionConfigSelectGroup> {
    let mut lists: Vec<(&str, &str, Vec<&meh_core::ModelInfo>)> = Vec::new();
    for (id, name, default_model) in providers {
        let mut models: Vec<&meh_core::ModelInfo> = Vec::new();
        for entry in entries.iter().filter(|e| &e.provider_id == id) {
            if !models.iter().any(|m| m.id == entry.info.id) {
                models.push(&entry.info);
            }
        }
        let rank = |info: &meh_core::ModelInfo| {
            if id == current_provider && info.id == current_model {
                0
            } else if default_model.as_deref() == Some(info.id.as_str()) {
                1
            } else if info.display_name.is_some() {
                2
            } else {
                3
            }
        };
        models.sort_by_key(|info| rank(info));
        lists.push((id, name, models));
    }
    let sizes: Vec<usize> = lists.iter().map(|(_, _, models)| models.len()).collect();
    let granted = allocate(&sizes, MODEL_OPTION_BUDGET);
    lists
        .into_iter()
        .zip(granted)
        .filter(|(_, count)| *count > 0)
        .map(|((id, name, models), count)| {
            let options = models
                .into_iter()
                .take(count)
                .map(|info| model_option(id, name, info))
                .collect();
            SessionConfigSelectGroup::new(id.to_string(), name.to_string(), options)
        })
        .collect()
}

fn model_option(
    provider_id: &str,
    provider_name: &str,
    info: &meh_core::ModelInfo,
) -> SessionConfigSelectOption {
    let value = meh_core::format_model_ref(provider_id, &info.id);
    // Clients that flatten groups (T3 Code) still need to tell providers apart.
    let label = format!(
        "{} ({provider_name})",
        info.display_name.as_deref().unwrap_or(&info.id)
    );
    let mut details = vec![value.clone()];
    if let Some(ctx) = info.context_window {
        details.push(format!("{} ctx", meh_core::format_context_window(ctx)));
    }
    if let Some(pricing) = info.pricing {
        details.push(pricing.compact_label());
    }
    if let Some(summary) = info.summary.as_deref() {
        details.push(summary.to_string());
    }
    SessionConfigSelectOption::new(value, label).description(details.join(" · "))
}

/// Flatten an ACP prompt into text. Text and resource links are baseline ACP content;
/// embedded text resources are inlined as fenced blocks. Binary content is refused.
pub(super) fn prompt_text(blocks: Vec<ContentBlock>) -> anyhow::Result<String> {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(text) => parts.push(text.text),
            ContentBlock::ResourceLink(link) => {
                parts.push(format!("[Referenced: {} ({})]", link.name, link.uri))
            }
            ContentBlock::Resource(resource) => match resource.resource {
                EmbeddedResourceResource::TextResourceContents(file) => parts.push(format!(
                    "<file uri=\"{}\">\n{}\n</file>",
                    file.uri, file.text
                )),
                _ => anyhow::bail!("binary embedded resources are not supported"),
            },
            _ => anyhow::bail!("only text, resource links, and text resources are supported"),
        }
    }
    Ok(parts.join("\n"))
}

/// ACP tool kind for a Meow Harness or MCP tool name, used for client icons.
fn tool_kind(name: &str) -> ToolKind {
    match name {
        "read_file" => ToolKind::Read,
        "write_file" | "edit_file" | "update_ui_style" => ToolKind::Edit,
        "glob" | "grep" | "web_search" => ToolKind::Search,
        "shell" | "remote_exec" | "manage_shell" | "spawn_subagent" => ToolKind::Execute,
        n if n.starts_with("web_fetch") || n.contains("fetch") => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

/// Short card title such as `shell: cargo test` or `read_file src/lib.rs`.
fn tool_title(name: &str, args: &serde_json::Value) -> String {
    let detail = ["command", "path", "pattern", "needle", "query"]
        .iter()
        .find_map(|key| args.get(*key).and_then(|v| v.as_str()));
    match detail {
        Some(detail) => {
            let detail: String = detail
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect();
            format!("{name}: {detail}")
        }
        None => name.to_string(),
    }
}

/// `session/update` announcing a tool call, with the file it touches when known.
pub(super) fn tool_started(id: &str, name: &str, arguments: &str, cwd: &Path) -> SessionUpdate {
    let args: serde_json::Value =
        serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::json!({}));
    let mut call = ToolCall::new(id.to_string(), tool_title(name, &args))
        .kind(tool_kind(name))
        .status(ToolCallStatus::InProgress)
        .raw_input(args.clone());
    if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
        let path = Path::new(path);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        call = call.locations(vec![ToolCallLocation::new(absolute)]);
    }
    SessionUpdate::ToolCall(call)
}

/// `session/update` completing a tool call with a preview of its output.
pub(super) fn tool_finished(id: &str, output: &str, is_error: bool) -> SessionUpdate {
    let mut preview: String = output.chars().take(TOOL_OUTPUT_PREVIEW_CHARS).collect();
    if preview.len() < output.len() {
        preview.push_str("\n…");
    }
    let status = if is_error {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let mut fields = ToolCallUpdateFields::new().status(status);
    if !preview.is_empty() {
        fields = fields.content(vec![ToolCallContent::from(ContentBlock::Text(
            TextContent::new(preview),
        ))]);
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

/// Permission title for a tool approval, matching the tool card title.
pub(super) fn approval_title(name: &str, arguments: &str) -> String {
    let args = serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::json!({}));
    tool_title(name, &args)
}

/// The permission request card for an approval raised while `tool_id` is running.
pub(super) fn permission_request(tool_id: &str, title: &str, arguments: &str) -> ToolCallUpdate {
    let raw_input = serde_json::from_str(arguments)
        .unwrap_or_else(|_| serde_json::Value::String(arguments.to_string()));
    ToolCallUpdate::new(
        tool_id.to_string(),
        ToolCallUpdateFields::new()
            .title(title.to_string())
            .raw_input(raw_input),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{ResourceLink, TextResourceContents};

    fn entry(provider: &str, id: &str, known: bool) -> ModelEntry {
        let mut info = meh_core::model_info(id);
        info.display_name = known.then(|| format!("Known {id}"));
        ModelEntry {
            provider_id: provider.into(),
            info,
        }
    }

    #[test]
    fn allocation_is_fair_and_reuses_leftover_budget() {
        assert_eq!(allocate(&[300, 2, 5], 200), vec![193, 2, 5]);
        assert_eq!(allocate(&[300, 300], 200), vec![100, 100]);
        assert_eq!(allocate(&[1, 1], 200), vec![1, 1]);
        assert_eq!(allocate(&[], 200), Vec::<usize>::new());
        assert_eq!(allocate(&[5, 5, 5], 2), vec![1, 1, 0]);
    }

    #[test]
    fn huge_catalog_cannot_hide_other_providers() {
        let mut entries: Vec<ModelEntry> = (0..400)
            .map(|n| entry("openrouter", &format!("vendor/model-{n:03}"), n == 399))
            .collect();
        entries.push(entry("local", "qwen", false));
        entries.push(entry("logfare", "a", false));
        let providers = vec![
            (
                "openrouter".into(),
                "OpenRouter".into(),
                Some("vendor/model-200".into()),
            ),
            ("local".into(), "Local".into(), None),
            ("logfare".into(), "Logfare".into(), None),
        ];
        let groups = model_groups(&entries, &providers, "local", "qwen");
        let names: Vec<_> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["OpenRouter", "Local", "Logfare"]);
        let total: usize = groups.iter().map(|g| g.options.len()).sum();
        assert_eq!(total, MODEL_OPTION_BUDGET);
        let router = &groups[0].options;
        // The provider default leads, then catalog-known models, then the rest in API order.
        assert_eq!(router[0].value.to_string(), "openrouter:vendor/model-200");
        assert_eq!(router[1].value.to_string(), "openrouter:vendor/model-399");
        assert_eq!(router[1].name, "Known vendor/model-399 (OpenRouter)");
        assert_eq!(groups[1].options[0].value.to_string(), "local:qwen");
    }

    #[test]
    fn prompt_flattens_text_links_and_text_resources() {
        let text = prompt_text(vec![
            ContentBlock::Text(TextContent::new("fix this")),
            ContentBlock::ResourceLink(ResourceLink::new("main.rs", "file:///w/main.rs")),
            ContentBlock::Resource(agent_client_protocol::v1::schema::EmbeddedResource::new(
                EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(
                    "fn main() {}",
                    "file:///w/lib.rs",
                )),
            )),
        ])
        .unwrap();
        assert_eq!(
            text,
            "fix this\n[Referenced: main.rs (file:///w/main.rs)]\n<file uri=\"file:///w/lib.rs\">\nfn main() {}\n</file>"
        );
    }

    #[test]
    fn tool_updates_carry_kind_title_location_and_status() {
        let SessionUpdate::ToolCall(call) = tool_started(
            "c1",
            "read_file",
            r#"{"path":"src/lib.rs"}"#,
            Path::new("/work"),
        ) else {
            panic!("expected a tool call");
        };
        assert_eq!(call.kind, ToolKind::Read);
        assert_eq!(call.title, "read_file: src/lib.rs");
        assert_eq!(call.status, ToolCallStatus::InProgress);
        assert_eq!(call.locations[0].path, Path::new("/work/src/lib.rs"));
        let SessionUpdate::ToolCallUpdate(update) = tool_finished("c1", &"x".repeat(5000), true)
        else {
            panic!("expected an update");
        };
        assert_eq!(update.fields.status, Some(ToolCallStatus::Failed));
        assert_eq!(update.fields.content.unwrap().len(), 1);
        assert_eq!(tool_kind("shell"), ToolKind::Execute);
        assert_eq!(
            tool_title("shell", &serde_json::json!({"command":"a\nb"})),
            "shell: a"
        );
    }
}
