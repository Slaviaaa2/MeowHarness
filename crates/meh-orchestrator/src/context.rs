//! Keeping a conversation inside the model's context window.
//!
//! Compaction is deterministic and loses only bulk: older tool outputs and tool-call
//! arguments are shortened first, then the oldest whole exchanges are dropped. The latest
//! exchange is always kept so the model never loses the user's current request.
use meh_providers::{ConversationMessage, ToolDefinition};

/// Bytes per token used for estimates. Deliberately low (English averages ~4) so code and
/// CJK text are not underestimated.
const BYTES_PER_TOKEN: usize = 3;
/// The most recent tool results are never shortened.
const KEEP_RECENT_TOOL_RESULTS: usize = 6;
/// What remains of an older tool result: its head and its tail.
const ELIDED_HEAD: usize = 600;
const ELIDED_TAIL: usize = 300;
/// String values of older tool-call arguments longer than this are shortened.
const ARGUMENT_STRING_LIMIT: usize = 400;
/// Share of the context window the conversation may fill before it is compacted; the rest is
/// left for the model's answer and reasoning.
const FILL_NUMERATOR: usize = 7;
const FILL_DENOMINATOR: usize = 10;
/// Prefixed to the first remaining user message once older exchanges were dropped.
pub const DROPPED_NOTE: &str =
    "[Earlier parts of this conversation were removed to fit the context window.]";

/// Rough token count of `text`.
pub fn estimate_text(text: &str) -> usize {
    text.len().div_ceil(BYTES_PER_TOKEN)
}

/// Rough token count of a conversation.
pub fn estimate_messages(messages: &[ConversationMessage]) -> usize {
    messages
        .iter()
        .map(|message| match message {
            ConversationMessage::User { text } => estimate_text(text) + 4,
            ConversationMessage::Assistant {
                text, tool_calls, ..
            } => {
                estimate_text(text)
                    + tool_calls
                        .iter()
                        .map(|c| estimate_text(&c.name) + estimate_text(&c.arguments) + 8)
                        .sum::<usize>()
                    + 4
            }
            ConversationMessage::ToolResult { content, .. } => estimate_text(content) + 8,
        })
        .sum()
}

/// Tokens taken by the parts of a request that compaction cannot shrink.
pub fn estimate_fixed(system_prompt: Option<&str>, tools: &[ToolDefinition]) -> usize {
    system_prompt.map_or(0, estimate_text)
        + tools
            .iter()
            .map(|t| {
                estimate_text(&t.name)
                    + estimate_text(&t.description)
                    + estimate_text(&t.input_schema.to_string())
            })
            .sum::<usize>()
}

/// Token budget for the messages of a request to a model with `context_window` tokens.
pub fn message_budget(context_window: u64, fixed: usize) -> usize {
    (context_window as usize)
        .saturating_mul(FILL_NUMERATOR)
        .checked_div(FILL_DENOMINATOR)
        .unwrap_or(0)
        .saturating_sub(fixed)
}

/// Whether a provider error says the request did not fit the model's context.
pub fn is_context_overflow(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "context length",
        "context_length",
        "context window",
        "context size",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "exceeds the context",
        "reduce the length",
        "token limit",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// Shrink `messages` until the estimate fits `budget` tokens. Returns whether anything changed.
pub fn compact(messages: &mut Vec<ConversationMessage>, budget: usize) -> bool {
    if estimate_messages(messages) <= budget {
        return false;
    }
    let mut changed = shorten_old_tool_traffic(messages);
    while estimate_messages(messages) > budget && drop_oldest_exchange(messages) {
        changed = true;
    }
    if estimate_messages(messages) > budget {
        // Only the current exchange is left: shorten even its recent tool results.
        changed |= shorten_tool_traffic(messages, 0);
    }
    changed
}

fn shorten_old_tool_traffic(messages: &mut [ConversationMessage]) -> bool {
    shorten_tool_traffic(messages, KEEP_RECENT_TOOL_RESULTS)
}

/// Shorten all tool results except the `keep` most recent, and the arguments of the tool
/// calls that produced them.
fn shorten_tool_traffic(messages: &mut [ConversationMessage], keep: usize) -> bool {
    let end = if keep == 0 {
        messages.len()
    } else {
        let results: Vec<usize> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m, ConversationMessage::ToolResult { .. }))
            .map(|(i, _)| i)
            .collect();
        match results.iter().rev().nth(keep - 1) {
            Some(&first_kept) => first_kept,
            None => return false,
        }
    };
    shorten_before(messages, end)
}

fn shorten_before(messages: &mut [ConversationMessage], end: usize) -> bool {
    let mut changed = false;
    for message in messages.iter_mut().take(end) {
        match message {
            ConversationMessage::ToolResult { content, .. } => {
                if let Some(short) = elide(content) {
                    *content = short;
                    changed = true;
                }
            }
            ConversationMessage::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    if let Some(short) = shorten_arguments(&call.arguments) {
                        call.arguments = short;
                        changed = true;
                    }
                }
            }
            ConversationMessage::User { .. } => {}
        }
    }
    changed
}

fn elide(content: &str) -> Option<String> {
    if content.len() <= ELIDED_HEAD + ELIDED_TAIL + 200 {
        return None;
    }
    let mut head = ELIDED_HEAD;
    while !content.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = content.len() - ELIDED_TAIL;
    while !content.is_char_boundary(tail) {
        tail += 1;
    }
    Some(format!(
        "{}\n…[{} bytes of older tool output removed to save context; run the tool again if needed]…\n{}",
        &content[..head],
        tail - head,
        &content[tail..]
    ))
}

/// Arguments JSON with long string values shortened; still a valid JSON object.
fn shorten_arguments(arguments: &str) -> Option<String> {
    if arguments.len() <= ARGUMENT_STRING_LIMIT * 2 {
        return None;
    }
    let mut value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let object = value.as_object_mut()?;
    let mut changed = false;
    for field in object.values_mut() {
        if let Some(text) = field.as_str().filter(|t| t.len() > ARGUMENT_STRING_LIMIT) {
            let mut end = ARGUMENT_STRING_LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            *field = serde_json::Value::String(format!(
                "{}…[{} bytes removed to save context]",
                &text[..end],
                text.len() - end
            ));
            changed = true;
        }
    }
    changed.then(|| value.to_string())
}

/// Remove the oldest exchange (a user message and everything up to the next user message).
/// The last exchange is never removed.
fn drop_oldest_exchange(messages: &mut Vec<ConversationMessage>) -> bool {
    let users: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, ConversationMessage::User { .. }))
        .map(|(i, _)| i)
        .collect();
    // Index of the second user message: everything before it is the oldest exchange.
    let Some(&next) = users.get(1) else {
        return false;
    };
    messages.drain(..next);
    if let Some(ConversationMessage::User { text }) = messages.first_mut() {
        if !text.starts_with(DROPPED_NOTE) {
            *text = format!("{DROPPED_NOTE}\n\n{text}");
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_providers::ToolCall;

    fn exchange(n: usize, output: &str) -> Vec<ConversationMessage> {
        vec![
            ConversationMessage::User {
                text: format!("request {n}"),
            },
            ConversationMessage::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: format!("c{n}"),
                    name: "write_file".into(),
                    arguments: serde_json::json!({"path": "a", "content": "x".repeat(5_000)})
                        .to_string(),
                }],
                provider_items: vec![],
            },
            ConversationMessage::ToolResult {
                tool_call_id: format!("c{n}"),
                content: output.into(),
                is_error: false,
            },
            ConversationMessage::Assistant {
                text: format!("done {n}"),
                tool_calls: vec![],
                provider_items: vec![],
            },
        ]
    }

    #[test]
    fn small_conversations_are_untouched() {
        let mut messages = exchange(1, "ok");
        let before = messages.clone();
        assert!(!compact(&mut messages, 100_000));
        assert_eq!(messages, before);
    }

    #[test]
    fn old_tool_traffic_is_shortened_before_exchanges_are_dropped() {
        let big = "y".repeat(20_000);
        let mut messages: Vec<_> = (0..10).flat_map(|n| exchange(n, &big)).collect();
        let full = estimate_messages(&messages);
        assert!(compact(&mut messages, full * 3 / 4));
        assert!(estimate_messages(&messages) <= full * 3 / 4);
        // Ten exchanges remain; only old tool traffic shrank.
        assert_eq!(
            messages
                .iter()
                .filter(|m| matches!(m, ConversationMessage::User { .. }))
                .count(),
            10
        );
        let ConversationMessage::ToolResult { content, .. } = &messages[2] else {
            panic!()
        };
        assert!(content.contains("removed to save context"));
        let ConversationMessage::ToolResult { content, .. } = &messages[messages.len() - 2] else {
            panic!()
        };
        assert_eq!(content.len(), big.len(), "recent output kept");
        let ConversationMessage::Assistant { tool_calls, .. } = &messages[1] else {
            panic!()
        };
        let args: serde_json::Value = serde_json::from_str(&tool_calls[0].arguments).unwrap();
        assert!(args["content"].as_str().unwrap().len() < 1_000);
    }

    #[test]
    fn oldest_exchanges_are_dropped_but_the_latest_survives() {
        let mut messages: Vec<_> = (0..5).flat_map(|n| exchange(n, "ok")).collect();
        assert!(compact(&mut messages, 50));
        let ConversationMessage::User { text } = &messages[0] else {
            panic!()
        };
        assert!(text.starts_with(DROPPED_NOTE));
        assert!(text.ends_with("request 4"));
        assert!(matches!(
            &messages[1],
            ConversationMessage::Assistant { .. }
        ));
    }

    #[test]
    fn recognizes_context_overflow_errors() {
        assert!(is_context_overflow(
            "HTTP 400: This model's maximum context length is 128000 tokens"
        ));
        assert!(is_context_overflow(
            "the request exceeds the available context size"
        ));
        assert!(!is_context_overflow("HTTP 401: invalid api key"));
    }
}
