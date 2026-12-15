//! HTTP adapters for OpenAI-compatible and Anthropic-compatible APIs.
use crate::{
    CompletionRequest, CompletionResponse, ConversationMessage, ConversationRequest,
    ProviderAdapter, StreamDelta, ToolDefinition, UsageTracker,
};
use meh_config::credentials::CredentialStore;
use meh_core::{
    MehError, ModelInfo, ProviderConfig, ProviderStatus, QuotaWindow, QuotaWindowKind, Result,
    TokenUsage, UsageSnapshot,
};
use reqwest::{
    blocking::{Client, Response},
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    io::{BufRead, BufReader},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Connect phase limit; a dead endpoint should fail fast.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Limit for response headers and for each individual stream read (blocking reqwest applies
/// it per read, not to the whole body), sized for slow local models and silent reasoning.
const READ_TIMEOUT: Duration = Duration::from_secs(300);
/// Backoff before each retry of a transient failure (connect error, 5xx, overload).
const RETRY_BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
/// A 429 is retried in place only when the server asks for at most this long.
const MAX_INLINE_RATE_LIMIT_WAIT_SECS: u64 = 10;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

struct Compat {
    config: ProviderConfig,
    credentials: Arc<dyn CredentialStore>,
    client: Client,
    headers: HeaderMap,
    anthropic: bool,
    bearer: bool,
    effort: std::sync::atomic::AtomicU8,
    latest: Mutex<Option<UsageSnapshot>>,
    /// Models that rejected the reasoning parameter; it is no longer sent for them.
    reasoning_unsupported: Mutex<HashSet<String>>,
}
impl Compat {
    fn new(
        config: ProviderConfig,
        credentials: Arc<dyn CredentialStore>,
        anthropic: bool,
    ) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(READ_TIMEOUT)
            .build()
            .map_err(|_| MehError::Config("cannot initialize HTTP client".into()))?;
        Ok(Self {
            config,
            credentials,
            client,
            headers: HeaderMap::new(),
            anthropic,
            bearer: false,
            effort: std::sync::atomic::AtomicU8::new(meh_core::ReasoningEffort::Auto.as_u8()),
            latest: Mutex::new(None),
            reasoning_unsupported: Mutex::new(HashSet::new()),
        })
    }
    fn endpoint(&self, path: &str) -> String {
        let base = self
            .config
            .base_url
            .as_deref()
            .unwrap_or(if self.anthropic {
                "https://api.anthropic.com/v1"
            } else {
                "https://api.openai.com/v1"
            })
            .trim_end_matches('/');
        format!("{base}/{path}")
    }
    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::blocking::RequestBuilder> {
        let mut builder = self
            .client
            .request(method, self.endpoint(path))
            .headers(self.headers.clone());
        if self.anthropic {
            builder = builder.header("anthropic-version", "2023-06-01");
        }
        if let Some(secret) = self.credentials.get_secret(&self.config.id)? {
            builder = if self.anthropic && !self.bearer {
                builder.header("x-api-key", secret)
            } else {
                builder.bearer_auth(secret)
            };
        }
        Ok(builder)
    }
    fn error(&self, message: &str) -> MehError {
        MehError::ProviderUnavailable {
            provider: self.config.id.clone(),
            message: message.into(),
        }
    }
    fn response(&self, response: Response) -> Result<Response> {
        let status = response.status();
        let headers = response.headers();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut windows = Vec::new();
        for (key, kind) in [
            ("requests", QuotaWindowKind::Rpm),
            ("tokens", QuotaWindowKind::Tpm),
        ] {
            let prefix = if self.anthropic {
                "anthropic-ratelimit"
            } else {
                "x-ratelimit"
            };
            let value = |part: &str| {
                headers
                    .get(format!("{prefix}-{part}-{key}"))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<f32>().ok())
            };
            // Anthropic names headers as requests-limit, unlike OpenAI's limit-requests.
            let a = |part: &str| {
                headers
                    .get(format!("{prefix}-{key}-{part}"))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<f32>().ok())
            };
            let (limit, remaining) = if self.anthropic {
                (a("limit"), a("remaining"))
            } else {
                (value("limit"), value("remaining"))
            };
            if let (Some(limit), Some(remaining)) = (limit, remaining) {
                if limit > 0.0 {
                    let reset = headers
                        .get(if self.anthropic {
                            format!("{prefix}-{key}-reset")
                        } else {
                            format!("{prefix}-reset-{key}")
                        })
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| parse_reset(v, now));
                    windows.push(QuotaWindow {
                        kind,
                        label: key.into(),
                        used_percent: ((limit - remaining) / limit * 100.0).clamp(0.0, 100.0),
                        remaining_secs: reset.map(|t| t.saturating_sub(now).max(0) as u64),
                        reset_at_unix: reset,
                    });
                }
            }
        }
        if let Ok(mut latest) = self.latest.lock() {
            *latest = Some(UsageSnapshot {
                provider_id: self.config.id.clone(),
                captured_at_unix: now,
                windows,
                reset_tickets: vec![],
                source_note: Some("HTTP response headers".into()),
            });
        }
        if status.as_u16() == 429 {
            return Err(MehError::RateLimited {
                provider: self.config.id.clone(),
                retry_after_secs: headers
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| parse_retry_after(v, now)),
                message: "HTTP 429".into(),
            });
        }
        if !status.is_success() {
            let detail = response
                .text()
                .ok()
                .and_then(|body| {
                    serde_json::from_str::<Value>(&body)
                        .ok()
                        .and_then(|v| {
                            v["error"]["message"]
                                .as_str()
                                .or_else(|| v["message"].as_str())
                                .map(str::to_string)
                        })
                        .or_else(|| {
                            let t = body.trim();
                            (!t.is_empty()).then(|| t.chars().take(240).collect())
                        })
                })
                .map(|m| format!("HTTP {status}: {m}"))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(self.error(&detail));
        }
        Ok(response)
    }
    fn models(&self, fallback: bool) -> Result<Vec<ModelInfo>> {
        let result = (|| {
            let response = self.response(
                self.request(reqwest::Method::GET, "models")?
                    .send()
                    .map_err(|e| self.send_error(&e))?,
            )?;
            let body: Value = response
                .json()
                .map_err(|_| self.error("invalid models response"))?;
            let models = body["data"]
                .as_array()
                .ok_or_else(|| self.error("invalid models response"))?;
            Ok(models
                .iter()
                .filter_map(|m| m["id"].as_str())
                .map(model)
                .collect::<Vec<_>>())
        })();
        match result {
            Err(MehError::ProviderUnavailable { .. })
                if fallback && self.config.default_model.is_some() =>
            {
                Ok(vec![model(self.config.default_model.as_deref().unwrap())])
            }
            other => other,
        }
    }
    fn complete(
        &self,
        req: CompletionRequest,
        tools: &[ToolDefinition],
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<CompletionResponse> {
        self.complete_conversation(
            ConversationRequest {
                model: req.model,
                system_prompt: req.system_prompt,
                messages: vec![ConversationMessage::User { text: req.prompt }],
            },
            tools,
            on_delta,
        )
    }
    /// Map a transport failure to a readable, secret-free message.
    fn send_error(&self, error: &reqwest::Error) -> MehError {
        let reason = if error.is_timeout() {
            "timed out waiting for the server".to_string()
        } else if error.is_connect() {
            "could not connect (is the endpoint reachable?)".to_string()
        } else {
            let mut text = error.to_string();
            if let Some(url) = error.url() {
                text = text.replace(url.as_str(), "<endpoint>");
            }
            text
        };
        self.error(&format!("request failed: {reason}"))
    }
    /// POST `body`, retrying transient failures (connect errors, 408/5xx/529 and short 429s)
    /// before any output has been streamed.
    fn post_with_retry(&self, path: &str, body: &Value) -> Result<Response> {
        let mut attempt = 0;
        loop {
            let sent = self.request(reqwest::Method::POST, path)?.json(body).send();
            let retryable = match sent {
                Err(error) if error.is_connect() => Err(self.send_error(&error)),
                Err(error) => return Err(self.send_error(&error)),
                Ok(response) => {
                    let status = response.status().as_u16();
                    match self.response(response) {
                        Ok(response) => return Ok(response),
                        Err(error) if matches!(status, 408 | 500 | 502 | 503 | 504 | 529) => {
                            Err(error)
                        }
                        Err(MehError::RateLimited {
                            retry_after_secs: Some(wait),
                            ..
                        }) if wait <= MAX_INLINE_RATE_LIMIT_WAIT_SECS
                            && attempt < RETRY_BACKOFF.len() =>
                        {
                            std::thread::sleep(Duration::from_secs(wait.max(1)));
                            attempt += 1;
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            match RETRY_BACKOFF.get(attempt) {
                Some(delay) => {
                    std::thread::sleep(*delay);
                    attempt += 1;
                }
                None => return retryable,
            }
        }
    }
    fn request_body(
        &self,
        req: &ConversationRequest,
        tools: &[ToolDefinition],
        reasoning: bool,
    ) -> Result<Value> {
        let effort = meh_core::ReasoningEffort::from_u8(
            self.effort.load(std::sync::atomic::Ordering::Acquire),
        );
        let mut body = if self.anthropic {
            // Extended thinking requires the latest tool-use turn to start with its thinking
            // block; history from another model (or with thinking off) has none to replay.
            let budget = effort
                .anthropic_budget_tokens()
                .filter(|_| reasoning && thinking_replayable(&req.messages));
            let messages = encode_messages(&req.messages, true, budget.is_some())?;
            let mut body =
                json!({"model":req.model,"max_tokens":16_384,"stream":true,"messages":messages});
            if let Some(budget) = budget {
                body["max_tokens"] = json!((budget + 8_192).max(16_384));
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            }
            if let Some(system) = &req.system_prompt {
                body["system"] = json!(system);
            }
            body
        } else {
            let mut messages = encode_messages(&req.messages, false, false)?;
            if let Some(system) = &req.system_prompt {
                messages.insert(0, json!({"role":"system","content":system}));
            }
            let mut body = json!({"model":req.model,"stream":true,"stream_options":{"include_usage":true},"messages":messages});
            if let Some(level) = effort.openai_api_value().filter(|_| reasoning) {
                body["reasoning_effort"] = json!(level);
            }
            body
        };
        if !tools.is_empty() {
            for tool in tools {
                if tool.name.trim().is_empty() || !tool.input_schema.is_object() {
                    return Err(MehError::Config(
                        "tool names must be nonempty and input schemas must be JSON objects".into(),
                    ));
                }
            }
            body["tools"] = Value::Array(tools.iter().map(|tool| {
                if self.anthropic {
                    json!({"name": tool.name, "description": tool.description, "input_schema": tool.input_schema})
                } else {
                    json!({"type": "function", "function": {"name": tool.name, "description": tool.description, "parameters": tool.input_schema}})
                }
            }).collect());
        }
        Ok(body)
    }
    fn complete_conversation(
        &self,
        req: ConversationRequest,
        tools: &[ToolDefinition],
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<CompletionResponse> {
        let path = if self.anthropic {
            "messages"
        } else {
            "chat/completions"
        };
        let mut reasoning = !self
            .reasoning_unsupported
            .lock()
            .is_ok_and(|set| set.contains(&req.model));
        let response = loop {
            let body = self.request_body(&req, tools, reasoning)?;
            let sent_reasoning =
                body.get("reasoning_effort").is_some() || body.get("thinking").is_some();
            match self.post_with_retry(path, &body) {
                // Many OpenAI-compatible models (and non-thinking Claude models) reject the
                // reasoning parameter outright; drop it for this model instead of failing.
                Err(MehError::ProviderUnavailable { message, .. })
                    if sent_reasoning && rejects_reasoning_parameter(&message) =>
                {
                    if let Ok(mut set) = self.reasoning_unsupported.lock() {
                        set.insert(req.model.clone());
                    }
                    reasoning = false;
                }
                other => break other?,
            }
        };
        self.read_stream(response, on_delta)
    }
    fn read_stream(
        &self,
        response: Response,
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<CompletionResponse> {
        let mut out = CompletionResponse {
            text: String::new(),
            usage: TokenUsage::default(),
            provider_items: vec![],
            tool_calls: vec![],
        };
        let mut state = StreamState::default();
        let mut data = String::new();
        let mut finished = false;
        for line in BufReader::new(response).lines() {
            let line = line.map_err(|e| self.error(&format!("stream read failed: {e}")))?;
            if line.is_empty() {
                if !data.is_empty() {
                    finished |= self.is_final_event(&data);
                    self.event(&data, &mut out, &mut state, on_delta)?;
                    data.clear();
                }
            } else if let Some(part) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(part.strip_prefix(' ').unwrap_or(part));
            }
        }
        if !data.is_empty() {
            finished |= self.is_final_event(&data);
            self.event(&data, &mut out, &mut state, on_delta)?;
        }
        if !finished {
            return Err(self.error("stream ended before completion"));
        }
        out.tool_calls = finish_tool_calls(state.calls);
        out.provider_items = state.thinking.into_values().collect();
        Ok(out)
    }
    fn is_final_event(&self, data: &str) -> bool {
        data == "[DONE]"
            || (self.anthropic
                && serde_json::from_str::<Value>(data)
                    .ok()
                    .is_some_and(|v| v["type"] == "message_stop"))
    }
    fn event(
        &self,
        data: &str,
        out: &mut CompletionResponse,
        state: &mut StreamState,
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<()> {
        if data == "[DONE]" {
            return Ok(());
        }
        let v: Value =
            serde_json::from_str(data).map_err(|_| self.error("invalid streaming event"))?;
        if v.get("error").is_some() || v["type"] == "error" {
            let detail = v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .or_else(|| v["message"].as_str())
                .map(|m| m.chars().take(240).collect::<String>());
            return Err(self.error(&match detail {
                Some(detail) => format!("provider stream error: {detail}"),
                None => "provider returned a streaming error".into(),
            }));
        }
        if self.anthropic {
            let i = v["index"].as_u64().unwrap_or(0);
            let block = &v["content_block"];
            if v["type"] == "content_block_start" {
                match block["type"].as_str() {
                    Some("tool_use") => {
                        let c = state.calls.entry(i).or_default();
                        c.id = block["id"].as_str().unwrap_or_default().into();
                        c.name = block["name"].as_str().unwrap_or_default().into();
                    }
                    Some("thinking" | "redacted_thinking") => {
                        state.thinking.insert(i, block.clone());
                    }
                    _ => {}
                }
            }
            let delta = &v["delta"];
            match delta["type"].as_str() {
                Some("thinking_delta") => {
                    if let Some(text) = delta["thinking"].as_str() {
                        if let Some(Value::String(acc)) =
                            state.thinking.get_mut(&i).map(|b| &mut b["thinking"])
                        {
                            acc.push_str(text);
                        }
                        on_delta(StreamDelta::Reasoning(text));
                    }
                }
                Some("signature_delta") => {
                    if let (Some(sig), Some(block)) =
                        (delta["signature"].as_str(), state.thinking.get_mut(&i))
                    {
                        let mut full = block["signature"].as_str().unwrap_or_default().to_string();
                        full.push_str(sig);
                        block["signature"] = json!(full);
                    }
                }
                _ => {
                    if let Some(text) = delta["text"].as_str() {
                        out.text.push_str(text);
                        on_delta(StreamDelta::Text(text));
                    }
                }
            }
            if let Some(part) = delta["partial_json"].as_str() {
                state.calls.entry(i).or_default().arguments.push_str(part);
            }
            let u = if v["type"] == "message_start" {
                &v["message"]["usage"]
            } else {
                &v["usage"]
            };
            if let Some(n) = u["input_tokens"].as_u64() {
                out.usage.input_tokens = n;
            }
            if let Some(n) = u["output_tokens"].as_u64() {
                out.usage.output_tokens = n;
            }
            if let Some(n) = u["cache_read_input_tokens"].as_u64() {
                out.usage.cache_read_tokens = n;
            }
            if let Some(n) = u["cache_creation_input_tokens"].as_u64() {
                out.usage.cache_write_tokens = n;
            }
        } else {
            let delta = &v["choices"][0]["delta"];
            // `reasoning_content`: DeepSeek, llama.cpp, vLLM, Qwen; `reasoning`: OpenRouter, Ollama.
            if let Some(thought) = delta["reasoning_content"]
                .as_str()
                .or_else(|| delta["reasoning"].as_str())
                .filter(|t| !t.is_empty())
            {
                on_delta(StreamDelta::Reasoning(thought));
            }
            if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                out.text.push_str(text);
                on_delta(StreamDelta::Text(text));
            }
            if let Some(items) = delta["tool_calls"].as_array() {
                for item in items {
                    merge_openai_tool_delta(&mut state.calls, item);
                }
            }
            let u = &v["usage"];
            if let Some(n) = u["prompt_tokens"].as_u64() {
                out.usage.input_tokens = n
            }
            if let Some(n) = u["completion_tokens"].as_u64() {
                out.usage.output_tokens = n
            }
            if let Some(n) = u["prompt_tokens_details"]["cached_tokens"].as_u64() {
                out.usage.cache_read_tokens = n
            }
        }
        Ok(())
    }
}

/// Accumulators for one streamed response.
#[derive(Default)]
struct StreamState {
    calls: BTreeMap<u64, ToolCall>,
    /// Anthropic thinking blocks by content index, replayed on the next tool-use turn.
    thinking: BTreeMap<u64, Value>,
}

/// Merge one OpenAI `delta.tool_calls[]` item. Ids and names are assigned once: several
/// OpenAI-compatible servers repeat them on every chunk, which naive appending duplicates.
fn merge_openai_tool_delta(calls: &mut BTreeMap<u64, ToolCall>, item: &Value) {
    let id = item["id"].as_str().filter(|s| !s.is_empty());
    let index = item["index"].as_u64().unwrap_or_else(|| {
        // Some servers omit `index`; a different id then starts a new call.
        match calls.iter().next_back() {
            Some((&last, call)) if id.is_none_or(|id| call.id.is_empty() || call.id == id) => last,
            Some((&last, _)) => last + 1,
            None => 0,
        }
    });
    let call = calls.entry(index).or_default();
    if let Some(id) = id {
        if call.id.is_empty() {
            call.id = id.into();
        }
    }
    if let Some(name) = item["function"]["name"].as_str().filter(|s| !s.is_empty()) {
        if call.name.is_empty() {
            call.name = name.into();
        } else if call.name != name {
            call.name.push_str(name);
        }
    }
    if let Some(arguments) = item["function"]["arguments"].as_str() {
        call.arguments.push_str(arguments);
    }
}

/// Drop nameless fragments, give id-less calls a stable id, and turn empty arguments into
/// `{}` so that a tool call can always be replayed in later requests.
fn finish_tool_calls(calls: BTreeMap<u64, ToolCall>) -> Vec<ToolCall> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    calls
        .into_iter()
        .filter(|(_, call)| !call.name.trim().is_empty())
        .map(|(index, mut call)| {
            if call.id.trim().is_empty() {
                call.id = format!("call_{index}_{nonce:08x}");
            }
            if call.arguments.trim().is_empty() {
                call.arguments = "{}".into();
            }
            call
        })
        .collect()
}

/// Whether an HTTP 400/422 body says the reasoning/thinking parameter is not accepted.
fn rejects_reasoning_parameter(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    (lower.starts_with("http 400") || lower.starts_with("http 422"))
        && (lower.contains("reasoning") || lower.contains("thinking"))
}

/// Anthropic extended thinking may only be enabled when the latest assistant turn, if it is
/// still waiting on tool results, carries its own thinking block to replay.
fn thinking_replayable(messages: &[ConversationMessage]) -> bool {
    if !matches!(
        messages.last(),
        Some(ConversationMessage::ToolResult { .. })
    ) {
        return true;
    }
    matches!(
        messages
            .iter()
            .rev()
            .find(|m| matches!(m, ConversationMessage::Assistant { .. })),
        Some(ConversationMessage::Assistant { provider_items, .. })
            if provider_items.iter().any(is_anthropic_thinking)
    )
}

fn is_anthropic_thinking(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some("thinking" | "redacted_thinking")
    )
}

/// Anthropic tool ids must match `^[A-Za-z0-9_-]+$`; ids minted by other providers may not.
fn anthropic_tool_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
// OpenAI uses duration strings; Anthropic uses RFC3339 timestamps.
fn parse_reset(value: &str, now: i64) -> Option<i64> {
    if let Ok(timestamp) =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
    {
        return Some(timestamp.unix_timestamp());
    }
    let mut total = 0.0f64;
    let mut rest = value;
    let mut saw_unit = false;
    while !rest.is_empty() {
        let len = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        if len == 0 {
            return None;
        }
        let number: f64 = rest[..len].parse().ok()?;
        rest = &rest[len..];
        let (factor, unit_len) = if rest.starts_with("ms") {
            (0.001, 2)
        } else if rest.starts_with('h') {
            (3600.0, 1)
        } else if rest.starts_with('m') {
            (60.0, 1)
        } else if rest.starts_with('s') {
            (1.0, 1)
        } else {
            return None;
        };
        total += number * factor;
        rest = &rest[unit_len..];
        saw_unit = true;
    }
    if !saw_unit || !total.is_finite() || total < 0.0 || total > i64::MAX as f64 {
        return None;
    }
    now.checked_add(total.ceil() as i64)
}
fn parse_retry_after(value: &str, now: i64) -> Option<u64> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds);
    }
    let date = httpdate::parse_http_date(value)
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(date.saturating_sub(now.max(0) as u64))
}

fn model(id: &str) -> ModelInfo {
    meh_core::model_info(id)
}
/// Encode portable history for the Chat Completions (`anthropic == false`) or Messages API.
/// `replay_thinking` prepends stored Anthropic thinking blocks to their assistant turns.
fn encode_messages(
    messages: &[ConversationMessage],
    anthropic: bool,
    replay_thinking: bool,
) -> Result<Vec<Value>> {
    if messages.is_empty() {
        return Err(MehError::Config(
            "conversation requires at least one message".into(),
        ));
    }
    let mut out: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            ConversationMessage::User { text } => out.push(json!({"role":"user","content":text})),
            ConversationMessage::Assistant {
                text,
                tool_calls,
                provider_items,
            } => {
                if tool_calls
                    .iter()
                    .any(|call| call.id.is_empty() || call.name.is_empty())
                {
                    return Err(MehError::Config("tool calls require an id and name".into()));
                }
                if anthropic {
                    let mut content: Vec<Value> = if replay_thinking {
                        provider_items
                            .iter()
                            .filter(|item| is_anthropic_thinking(item))
                            .cloned()
                            .collect()
                    } else {
                        Vec::new()
                    };
                    if !text.is_empty() {
                        content.push(json!({"type":"text","text":text}));
                    }
                    for call in tool_calls {
                        let input = serde_json::from_str::<Value>(&call.arguments)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({}));
                        content.push(json!({"type":"tool_use","id":anthropic_tool_id(&call.id),"name":call.name,"input":input}));
                    }
                    // An empty reply (no text, no tools) is skipped; the Messages API merges
                    // the surrounding user turns.
                    if !content.is_empty() {
                        out.push(json!({"role":"assistant","content":content}));
                    }
                } else {
                    let mut item = json!({"role":"assistant","content": if text.is_empty() && !tool_calls.is_empty() { Value::Null } else { json!(text) }});
                    if !tool_calls.is_empty() {
                        item["tool_calls"] = json!(tool_calls.iter().map(|call| {
                            let arguments = if serde_json::from_str::<Value>(&call.arguments).is_ok_and(|v| v.is_object()) {
                                call.arguments.clone()
                            } else {
                                "{}".to_string()
                            };
                            json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":arguments}})
                        }).collect::<Vec<_>>());
                    }
                    out.push(item);
                }
            }
            ConversationMessage::ToolResult {
                tool_call_id,
                content,
                is_error,
            } => {
                if tool_call_id.is_empty() {
                    return Err(MehError::Config("tool result requires a call id".into()));
                }
                if anthropic {
                    let block = json!({"type":"tool_result","tool_use_id":anthropic_tool_id(tool_call_id),"content":content,"is_error":is_error});
                    if let Some(last) = out
                        .last_mut()
                        .filter(|last| last["role"] == "user" && last["content"].is_array())
                    {
                        last["content"].as_array_mut().unwrap().push(block);
                    } else {
                        out.push(json!({"role":"user","content":[block]}));
                    }
                } else {
                    let output = if *is_error {
                        format!("Tool error: {content}")
                    } else {
                        content.clone()
                    };
                    out.push(json!({"role":"tool","tool_call_id":tool_call_id,"content":output}));
                }
            }
        }
    }
    Ok(out)
}

/// Adapt a text-only callback to the delta stream, dropping reasoning.
fn text_only<'a>(callback: &'a mut dyn FnMut(&str)) -> impl FnMut(StreamDelta<'_>) + 'a {
    move |delta| {
        if let StreamDelta::Text(text) = delta {
            callback(text);
        }
    }
}

macro_rules! adapter {
    ($name:ident,$anthropic:expr) => {
        pub struct $name(Compat);
        impl $name {
            pub fn new(
                config: ProviderConfig,
                credentials: Arc<dyn CredentialStore>,
            ) -> Result<Self> {
                Ok(Self(Compat::new(config, credentials, $anthropic)?))
            }
            pub fn with_header(mut self, name: &str, value: &str) -> Result<Self> {
                let name = HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| MehError::Config("invalid header name".into()))?;
                let value = HeaderValue::from_str(value)
                    .map_err(|_| MehError::Config("invalid header value".into()))?;
                self.0.headers.insert(name, value);
                Ok(self)
            }
            pub fn with_bearer_auth(mut self) -> Self {
                self.0.bearer = true;
                self
            }
            pub fn complete_stream(
                &self,
                request: CompletionRequest,
                mut callback: impl FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0.complete(request, &[], &mut text_only(&mut callback))
            }
            /// Stream a structured conversation while preserving tool calls and results.
            pub fn complete_conversation_stream(
                &self,
                request: ConversationRequest,
                tools: &[ToolDefinition],
                mut callback: impl FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0
                    .complete_conversation(request, tools, &mut text_only(&mut callback))
            }
            /// Stream text while supplying tool definitions to the provider.
            pub fn complete_stream_with_tools(
                &self,
                request: CompletionRequest,
                tools: &[ToolDefinition],
                mut callback: impl FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0
                    .complete(request, tools, &mut text_only(&mut callback))
            }
        }
        impl ProviderAdapter for $name {
            fn config(&self) -> &ProviderConfig {
                &self.0.config
            }
            fn health_check(&self) -> Result<ProviderStatus> {
                if !self.0.config.enabled {
                    return Ok(ProviderStatus::Disabled);
                }
                match self.0.models(false) {
                    Ok(_) => Ok(ProviderStatus::Ready),
                    Err(MehError::RateLimited {
                        retry_after_secs, ..
                    }) => Ok(ProviderStatus::RateLimited {
                        window: "API".into(),
                        remaining_secs: retry_after_secs,
                        reset_at_unix: None,
                        reason: None,
                    }),
                    Err(e) => Err(e),
                }
            }
            fn list_models(&self) -> Result<Vec<ModelInfo>> {
                self.0.models(true)
            }
            fn set_effort(&self, effort: meh_core::ReasoningEffort) {
                self.0
                    .effort
                    .store(effort.as_u8(), std::sync::atomic::Ordering::Release);
            }
            fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
                self.0.complete(request, &[], &mut |_| {})
            }
            fn complete_streamed(
                &self,
                request: CompletionRequest,
                callback: &mut dyn FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0.complete(request, &[], &mut text_only(callback))
            }
            fn complete_conversation_streamed(
                &self,
                request: ConversationRequest,
                tools: &[ToolDefinition],
                on_delta: &mut dyn FnMut(StreamDelta<'_>),
            ) -> Result<CompletionResponse> {
                self.0.complete_conversation(request, tools, on_delta)
            }
            fn complete_conversation(
                &self,
                request: ConversationRequest,
                tools: &[ToolDefinition],
            ) -> Result<CompletionResponse> {
                self.0.complete_conversation(request, tools, &mut |_| {})
            }
            fn complete_with_tools(
                &self,
                request: CompletionRequest,
                tools: &[ToolDefinition],
            ) -> Result<CompletionResponse> {
                self.0.complete(request, tools, &mut |_| {})
            }
        }
        impl UsageTracker for $name {
            fn fetch_usage(&self) -> Result<UsageSnapshot> {
                self.0
                    .latest
                    .lock()
                    .map_err(|_| self.0.error("usage state unavailable"))?
                    .clone()
                    .ok_or_else(|| self.0.error("no response headers received yet"))
            }
            fn use_reset_ticket(&self, _: &str) -> Result<UsageSnapshot> {
                Err(self.0.error("reset tickets are unsupported"))
            }
        }
    };
}
adapter!(OpenAiCompatAdapter, false);
adapter!(AnthropicCompatAdapter, true);

/// xAI uses the OpenAI-compatible API; credentials remain in the credential store.
pub struct GrokAdapter(OpenAiCompatAdapter);
impl GrokAdapter {
    pub fn new(mut config: ProviderConfig, credentials: Arc<dyn CredentialStore>) -> Result<Self> {
        if config.base_url.is_none() {
            config.base_url = Some("https://api.x.ai/v1".into());
        }
        Ok(Self(OpenAiCompatAdapter::new(config, credentials)?))
    }
}
impl ProviderAdapter for GrokAdapter {
    fn config(&self) -> &ProviderConfig {
        self.0.config()
    }
    fn health_check(&self) -> Result<ProviderStatus> {
        self.0.health_check()
    }
    fn list_models(&self) -> Result<Vec<ModelInfo>> {
        self.0.list_models()
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.0.complete(request)
    }
    fn complete_streamed(
        &self,
        request: CompletionRequest,
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        self.0.complete_streamed(request, callback)
    }
    fn complete_conversation_streamed(
        &self,
        request: ConversationRequest,
        tools: &[ToolDefinition],
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<CompletionResponse> {
        self.0
            .complete_conversation_streamed(request, tools, on_delta)
    }
    fn complete_conversation(
        &self,
        request: ConversationRequest,
        tools: &[ToolDefinition],
    ) -> Result<CompletionResponse> {
        self.0.complete_conversation(request, tools)
    }
    fn complete_with_tools(
        &self,
        request: CompletionRequest,
        tools: &[ToolDefinition],
    ) -> Result<CompletionResponse> {
        self.0.complete_with_tools(request, tools)
    }
}
impl UsageTracker for GrokAdapter {
    fn fetch_usage(&self) -> Result<UsageSnapshot> {
        self.0.fetch_usage()
    }
    fn use_reset_ticket(&self, ticket_id: &str) -> Result<UsageSnapshot> {
        self.0.use_reset_ticket(ticket_id)
    }
}

/// Google Gemini's OpenAI-compatible API adapter.
pub struct GeminiAdapter(OpenAiCompatAdapter);

/// Default base URL for the Gemini OpenAI-compatible API.
pub const GEMINI_DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";

impl GeminiAdapter {
    /// Creates a Gemini adapter, using Google's OpenAI-compatible endpoint by default.
    pub fn new(mut config: ProviderConfig, credentials: Arc<dyn CredentialStore>) -> Result<Self> {
        if config
            .base_url
            .as_deref()
            .is_none_or(|url| url.trim().is_empty())
        {
            config.base_url = Some(GEMINI_DEFAULT_BASE_URL.into());
        }
        config.kind = meh_core::ProviderKind::Gemini;
        Ok(Self(OpenAiCompatAdapter::new(config, credentials)?))
    }
}

/// Delegates Gemini API operations to the OpenAI-compatible implementation.
impl ProviderAdapter for GeminiAdapter {
    fn config(&self) -> &ProviderConfig {
        self.0.config()
    }
    fn health_check(&self) -> Result<ProviderStatus> {
        self.0.health_check()
    }
    fn list_models(&self) -> Result<Vec<ModelInfo>> {
        self.0.list_models()
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.0.complete(request)
    }
    fn complete_streamed(
        &self,
        request: CompletionRequest,
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        self.0.complete_streamed(request, callback)
    }
    fn complete_conversation_streamed(
        &self,
        request: ConversationRequest,
        tools: &[ToolDefinition],
        on_delta: &mut dyn FnMut(StreamDelta<'_>),
    ) -> Result<CompletionResponse> {
        self.0
            .complete_conversation_streamed(request, tools, on_delta)
    }
    fn complete_conversation(
        &self,
        request: ConversationRequest,
        tools: &[ToolDefinition],
    ) -> Result<CompletionResponse> {
        self.0.complete_conversation(request, tools)
    }
    fn complete_with_tools(
        &self,
        request: CompletionRequest,
        tools: &[ToolDefinition],
    ) -> Result<CompletionResponse> {
        self.0.complete_with_tools(request, tools)
    }
}

/// Delegates quota tracking to the OpenAI-compatible implementation.
impl UsageTracker for GeminiAdapter {
    fn fetch_usage(&self) -> Result<UsageSnapshot> {
        self.0.fetch_usage()
    }
    fn use_reset_ticket(&self, ticket_id: &str) -> Result<UsageSnapshot> {
        self.0.use_reset_ticket(ticket_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_config::credentials::InMemoryCredentialStore;
    use meh_core::{AuthMethod, ProviderKind};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    fn server(response: impl Into<String>) -> (String, thread::JoinHandle<String>) {
        let (url, handle) = serve_many(vec![response.into()]);
        (url, thread::spawn(move || handle.join().unwrap().remove(0)))
    }
    /// Answer one connection per canned response, in order; returns the raw requests.
    fn serve_many(responses: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let h = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let n = stream.read(&mut buffer).unwrap();
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..n]);
                    if let Some(p) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..p]);
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|s| s.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= p + 4 + len {
                            break;
                        }
                    }
                }
                stream.write_all(response.as_bytes()).unwrap();
                requests.push(String::from_utf8(bytes).unwrap());
            }
            requests
        });
        (url, h)
    }
    fn body_of(request: &str) -> Value {
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
    }
    fn sse(events: &[&str]) -> String {
        let mut out = String::from(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        for event in events {
            out.push_str(&format!("data: {event}\n\n"));
        }
        out
    }
    #[test]
    fn rejected_reasoning_parameter_is_dropped_and_remembered() {
        let rejected = r#"{"error":{"message":"Unsupported parameter: 'reasoning_effort' is not supported with this model."}}"#;
        let (url, h) = serve_many(vec![
            format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rejected}",
                rejected.len()
            ),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"}}]}"#, "[DONE]"]),
            sse(&[r#"{"choices":[{"delta":{"content":"again"}}]}"#, "[DONE]"]),
        ]);
        let a = OpenAiCompatAdapter::new(config(url, false), store()).unwrap();
        a.set_effort(meh_core::ReasoningEffort::Medium);
        assert_eq!(a.complete(req()).unwrap().text, "ok");
        assert_eq!(a.complete(req()).unwrap().text, "again");
        let requests = h.join().unwrap();
        assert_eq!(body_of(&requests[0])["reasoning_effort"], "medium");
        assert!(body_of(&requests[1]).get("reasoning_effort").is_none());
        assert!(body_of(&requests[2]).get("reasoning_effort").is_none());
    }
    #[test]
    fn transient_server_errors_are_retried() {
        let (url, h) =
            serve_many(vec![
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
            sse(&[r#"{"choices":[{"delta":{"content":"recovered"}}]}"#, "[DONE]"]),
        ]);
        let a = OpenAiCompatAdapter::new(config(url, false), store()).unwrap();
        assert_eq!(a.complete(req()).unwrap().text, "recovered");
        assert_eq!(h.join().unwrap().len(), 2);
    }
    #[test]
    fn reasoning_streams_separately_from_answer_text() {
        let (url, h) = server(sse(&[
            r#"{"choices":[{"delta":{"reasoning_content":"think "}}]}"#,
            r#"{"choices":[{"delta":{"reasoning":"more"}}]}"#,
            r#"{"choices":[{"delta":{"content":"answer"}}]}"#,
            r#"{"error":{"message":"overloaded"}}"#,
        ]));
        let a = OpenAiCompatAdapter::new(config(url, false), store()).unwrap();
        let mut seen = Vec::new();
        let error = a
            .complete_conversation_streamed(
                ConversationRequest {
                    model: "m".into(),
                    system_prompt: None,
                    messages: vec![ConversationMessage::User { text: "q".into() }],
                },
                &[],
                &mut |delta| seen.push(format!("{delta:?}")),
            )
            .unwrap_err();
        assert!(error.to_string().contains("overloaded"), "{error}");
        assert_eq!(
            seen,
            [
                r#"Reasoning("think ")"#,
                r#"Reasoning("more")"#,
                r#"Text("answer")"#
            ]
        );
        h.join().unwrap();
    }
    #[test]
    fn anthropic_thinking_is_captured_and_replayed_on_tool_turns() {
        let (url, h) = server(sse(&[
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"go"}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
            r#"{"type":"message_stop"}"#,
        ]));
        let a = AnthropicCompatAdapter::new(config(url, true), store()).unwrap();
        a.set_effort(meh_core::ReasoningEffort::Medium);
        let first = a.complete(req()).unwrap();
        h.join().unwrap();
        assert_eq!(
            first.provider_items,
            [json!({"type":"thinking","thinking":"plan","signature":"sig"})]
        );
        let history = |provider_items: Vec<Value>| ConversationRequest {
            model: "m".into(),
            system_prompt: None,
            messages: vec![
                ConversationMessage::User { text: "q".into() },
                ConversationMessage::Assistant {
                    text: String::new(),
                    tool_calls: first.tool_calls.clone(),
                    provider_items,
                },
                ConversationMessage::ToolResult {
                    tool_call_id: "toolu_1".into(),
                    content: "done".into(),
                    is_error: false,
                },
            ],
        };
        let body =
            a.0.request_body(&history(first.provider_items.clone()), &[], true)
                .unwrap();
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["messages"][1]["content"][0]["type"], "thinking");
        assert_eq!(body["messages"][1]["content"][0]["signature"], "sig");
        // A tool turn produced without thinking (e.g. by another model) cannot be continued
        // with thinking enabled, so thinking is left off for that request.
        let body = a.0.request_body(&history(vec![]), &[], true).unwrap();
        assert!(body.get("thinking").is_none());
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
    }
    fn config(url: String, anthropic: bool) -> ProviderConfig {
        ProviderConfig {
            id: "test".into(),
            display_name: "test".into(),
            kind: if anthropic {
                ProviderKind::AnthropicCompat
            } else {
                ProviderKind::OpenAiCompat
            },
            enabled: true,
            base_url: Some(url),
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::ApiKey,
            reset_ticket_supported: false,
        }
    }
    fn store() -> Arc<dyn CredentialStore> {
        let s = InMemoryCredentialStore::default();
        s.set_secret("test", "secret").unwrap();
        Arc::new(s)
    }
    #[test]
    fn gemini_default_and_explicit_base_url_and_kind() {
        let mut cfg = config(String::new(), false);
        cfg.base_url = None;
        let adapter = GeminiAdapter::new(cfg, store()).unwrap();
        assert_eq!(
            adapter.config().base_url.as_deref(),
            Some(GEMINI_DEFAULT_BASE_URL)
        );
        assert_eq!(adapter.kind(), ProviderKind::Gemini);
        let explicit = "http://localhost:1234/v1";
        let mut cfg = config(explicit.into(), false);
        cfg.kind = ProviderKind::OpenAiCompat;
        let adapter = GeminiAdapter::new(cfg, store()).unwrap();
        assert_eq!(adapter.config().base_url.as_deref(), Some(explicit));
        assert_eq!(adapter.kind(), ProviderKind::Gemini);
    }

    #[test]
    fn gemini_completion_uses_endpoint_and_bearer_credential() {
        let (url, handle) = server("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n");
        let adapter = GeminiAdapter::new(config(url, false), store()).unwrap();
        adapter.complete(req()).unwrap();
        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions"));
        assert!(request
            .to_lowercase()
            .contains("authorization: bearer secret"));
    }
    fn req() -> CompletionRequest {
        CompletionRequest {
            model: "m".into(),
            system_prompt: None,
            prompt: "hi".into(),
        }
    }
    #[test]
    fn trait_stream_delivers_text_before_response_finishes() {
        use std::io::{Read, Write};
        use std::sync::mpsc;
        use std::time::Duration;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (release_tx, release_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n").unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            stream.write_all(b"data: [DONE]\n\n").unwrap();
        });
        let adapter = OpenAiCompatAdapter::new(config(url, false), store()).unwrap();
        let (delta_tx, delta_rx) = mpsc::channel();
        let client = std::thread::spawn(move || {
            let adapter: &dyn ProviderAdapter = &adapter;
            adapter
                .complete_conversation_streamed(
                    ConversationRequest {
                        model: "m".into(),
                        system_prompt: None,
                        messages: vec![ConversationMessage::User {
                            text: "hello".into(),
                        }],
                    },
                    &[],
                    &mut |delta| {
                        if let StreamDelta::Text(text) = delta {
                            delta_tx.send(text.to_owned()).unwrap();
                        }
                    },
                )
                .unwrap()
        });
        assert_eq!(
            delta_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            "first"
        );
        release_tx.send(()).unwrap();
        assert_eq!(client.join().unwrap().text, "first");
        server.join().unwrap();
    }
    #[test]
    fn openai_streams_and_assembles_tools() {
        let (url,h)=server("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"Hello\",\"tool_calls\":[{\"index\":0,\"id\":\"id\",\"function\":{\"name\":\"go\",\"arguments\":\"{\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"}\"}}]}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n");
        let a = OpenAiCompatAdapter::new(config(url, false), store())
            .unwrap()
            .with_header("x-custom", "yes")
            .unwrap();
        let mut seen = String::new();
        let r = a.complete_stream(req(), |s| seen.push_str(s)).unwrap();
        assert_eq!(seen, "Hello");
        assert_eq!(r.tool_calls[0].arguments, "{}");
        assert_eq!(r.usage.output_tokens, 3);
        let request = h.join().unwrap();
        assert!(request
            .to_lowercase()
            .contains("authorization: bearer secret"));
        assert!(request.contains("x-custom: yes"));
    }
    #[test]
    fn anthropic_stream_and_429() {
        let (url,h)=server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"i\",\"name\":\"go\"}}\n\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"partial_json\":\"{}\"}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\ndata: {\"type\":\"message_stop\"}\n\n");
        let a = AnthropicCompatAdapter::new(config(url, true), store()).unwrap();
        let r = a.complete(req()).unwrap();
        assert_eq!(r.tool_calls[0].name, "go");
        assert_eq!(r.usage.output_tokens, 4);
        assert!(h.join().unwrap().contains("x-api-key: secret"));
        let (url, h) = server(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 15\r\nContent-Length: 0\r\n\r\n",
        );
        let a = AnthropicCompatAdapter::new(config(url, true), store()).unwrap();
        assert!(matches!(
            a.complete(req()),
            Err(MehError::RateLimited {
                retry_after_secs: Some(15),
                ..
            })
        ));
        h.join().unwrap();
    }
    #[test]
    fn sends_provider_specific_tool_definitions() {
        let tool = ToolDefinition {
            name: "lookup".into(),
            description: "Find an item".into(),
            input_schema: json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
        };
        for anthropic in [false, true] {
            let body = if anthropic {
                "data: {\"type\":\"message_stop\"}\n\n"
            } else {
                "data: [DONE]\n\n"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let (url, h) = server(response);
            let adapter: Box<dyn ProviderAdapter> = if anthropic {
                Box::new(AnthropicCompatAdapter::new(config(url, true), store()).unwrap())
            } else {
                Box::new(OpenAiCompatAdapter::new(config(url, false), store()).unwrap())
            };
            adapter
                .complete_with_tools(req(), std::slice::from_ref(&tool))
                .unwrap();
            let request = h.join().unwrap();
            let payload: Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            let sent = &payload["tools"][0];
            if anthropic {
                assert_eq!(sent["name"], "lookup");
                assert_eq!(sent["input_schema"], tool.input_schema);
                assert!(sent.get("function").is_none());
            } else {
                assert_eq!(sent["type"], "function");
                assert_eq!(sent["function"]["name"], "lookup");
                assert_eq!(sent["function"]["parameters"], tool.input_schema);
            }
        }
    }
    #[test]
    fn sends_history_and_tool_results_for_both_protocols() {
        for anthropic in [false, true] {
            let body = if anthropic {
                "data: {\"type\":\"message_stop\"}\n\n"
            } else {
                "data: [DONE]\n\n"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let (url, server) = server(response);
            let adapter: Box<dyn ProviderAdapter> = if anthropic {
                Box::new(AnthropicCompatAdapter::new(config(url, true), store()).unwrap())
            } else {
                Box::new(OpenAiCompatAdapter::new(config(url, false), store()).unwrap())
            };
            let history = ConversationRequest {
                model: "model".into(),
                system_prompt: Some("system".into()),
                messages: vec![
                    ConversationMessage::User {
                        text: "question".into(),
                    },
                    ConversationMessage::Assistant {
                        text: "checking".into(),
                        tool_calls: vec![
                            ToolCall {
                                id: "call-1".into(),
                                name: "lookup".into(),
                                arguments: r#"{"id":1}"#.into(),
                            },
                            ToolCall {
                                id: "call-2".into(),
                                name: "lookup".into(),
                                arguments: "{}".into(),
                            },
                        ],
                        provider_items: vec![],
                    },
                    ConversationMessage::ToolResult {
                        tool_call_id: "call-1".into(),
                        content: "found".into(),
                        is_error: false,
                    },
                    ConversationMessage::ToolResult {
                        tool_call_id: "call-2".into(),
                        content: "failed".into(),
                        is_error: true,
                    },
                ],
            };
            adapter.complete_conversation(history, &[]).unwrap();
            let request = server.join().unwrap();
            let payload: Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            let messages = payload["messages"].as_array().unwrap();
            if anthropic {
                assert_eq!(payload["system"], "system");
                assert_eq!(messages[1]["content"][1]["input"]["id"], 1);
                assert_eq!(messages[2]["content"][0]["tool_use_id"], "call-1");
                assert_eq!(messages[2]["content"][1]["is_error"], true);
            } else {
                assert_eq!(messages[0]["role"], "system");
                assert_eq!(
                    messages[2]["tool_calls"][0]["function"]["arguments"],
                    r#"{"id":1}"#
                );
                assert_eq!(messages[3]["tool_call_id"], "call-1");
                assert_eq!(messages[4]["content"], "Tool error: failed");
            }
        }
    }
    #[test]
    fn malformed_tool_arguments_are_repaired_instead_of_poisoning_history() {
        let call = |id: &str, arguments: &str| ToolCall {
            id: id.into(),
            name: "tool".into(),
            arguments: arguments.into(),
        };
        let history = vec![ConversationMessage::Assistant {
            text: String::new(),
            tool_calls: vec![call("bad.id:1", "broken")],
            provider_items: vec![],
        }];
        let anthropic = encode_messages(&history, true, false).unwrap();
        assert_eq!(anthropic[0]["content"][0]["input"], json!({}));
        assert_eq!(anthropic[0]["content"][0]["id"], "bad_id_1");
        let openai = encode_messages(&history, false, false).unwrap();
        assert_eq!(openai[0]["tool_calls"][0]["function"]["arguments"], "{}");
        let missing_id = vec![ConversationMessage::Assistant {
            text: String::new(),
            tool_calls: vec![call("", "{}")],
            provider_items: vec![],
        }];
        assert!(encode_messages(&missing_id, false, false).is_err());
        // An empty assistant turn is dropped for Anthropic rather than rejected.
        let empty = vec![
            ConversationMessage::User { text: "a".into() },
            ConversationMessage::Assistant {
                text: String::new(),
                tool_calls: vec![],
                provider_items: vec![],
            },
            ConversationMessage::User { text: "b".into() },
        ];
        assert_eq!(encode_messages(&empty, true, false).unwrap().len(), 2);
    }
    #[test]
    fn tool_deltas_tolerate_repeated_ids_names_and_missing_index() {
        let mut calls = BTreeMap::new();
        for item in [
            json!({"index":0,"id":"c1","function":{"name":"read_file","arguments":"{\"pa"}}),
            json!({"index":0,"id":"c1","function":{"name":"read_file","arguments":"th\":1}"}}),
            json!({"id":"c2","function":{"name":"grep","arguments":""}}),
            json!({"function":{"arguments":"{}"}}),
            json!({"index":5,"function":{"arguments":"orphan"}}),
        ] {
            merge_openai_tool_delta(&mut calls, &item);
        }
        let calls = finish_tool_calls(calls);
        assert_eq!(calls.len(), 2, "nameless fragments are dropped");
        assert_eq!(calls[0].id, "c1");
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, r#"{"path":1}"#);
        assert_eq!(calls[1].id, "c2");
        assert_eq!(calls[1].name, "grep");
        assert_eq!(calls[1].arguments, "{}");
        let mut unnamed = BTreeMap::new();
        merge_openai_tool_delta(&mut unnamed, &json!({"index":0,"function":{"name":"x"}}));
        let unnamed = finish_tool_calls(unnamed);
        assert!(unnamed[0].id.starts_with("call_0_"));
        assert_eq!(unnamed[0].arguments, "{}");
    }
    #[test]
    fn rejects_invalid_tool_schema_before_network() {
        let a = OpenAiCompatAdapter::new(config("http://127.0.0.1:1/v1".into(), false), store())
            .unwrap();
        let tool = ToolDefinition {
            name: "x".into(),
            description: String::new(),
            input_schema: json!("not an object"),
        };
        assert!(matches!(
            a.complete_with_tools(req(), &[tool]),
            Err(MehError::Config(_))
        ));
    }
    #[test]
    fn incomplete_stream_is_error() {
        let (url, h) = server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n");
        let a = OpenAiCompatAdapter::new(config(url, false), store()).unwrap();
        let mut delivered = String::new();
        assert!(a
            .complete_streamed(req(), &mut |delta| delivered.push_str(delta))
            .is_err());
        assert_eq!(delivered, "partial");
        h.join().unwrap();
    }
    #[test]
    fn parses_reset_and_retry_dates() {
        assert_eq!(parse_reset("1h2m3s", 100), Some(3823));
        assert_eq!(parse_reset("250ms", 100), Some(101));
        assert_eq!(parse_reset("2025-01-01T00:00:00Z", 0), Some(1735689600));
        assert_eq!(
            parse_retry_after("Wed, 01 Jan 2025 00:00:00 GMT", 1735689590),
            Some(10)
        );
        assert_eq!(parse_reset("invalid", 0), None);
    }
    #[test]
    fn discovers_models_and_quota() {
        let (url,h)=server("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nx-ratelimit-limit-requests: 100\r\nx-ratelimit-remaining-requests: 20\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"model-1\"}]}");
        let a = OpenAiCompatAdapter::new(config(url, false), store()).unwrap();
        assert_eq!(a.list_models().unwrap()[0].id, "model-1");
        assert_eq!(a.fetch_usage().unwrap().windows[0].used_percent, 80.0);
        assert!(h.join().unwrap().starts_with("GET /v1/models"));
    }
}
