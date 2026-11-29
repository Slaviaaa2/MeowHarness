//! HTTP adapters for OpenAI-compatible and Anthropic-compatible APIs.
use crate::{
    CompletionRequest, CompletionResponse, ConversationMessage, ConversationRequest,
    ProviderAdapter, ToolDefinition, UsageTracker,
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
    collections::BTreeMap,
    io::{BufRead, BufReader},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
}
impl Compat {
    fn new(
        config: ProviderConfig,
        credentials: Arc<dyn CredentialStore>,
        anthropic: bool,
    ) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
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
                    .map_err(|_| self.error("model discovery request failed"))?,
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
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        self.complete_conversation(
            ConversationRequest {
                model: req.model,
                system_prompt: req.system_prompt,
                messages: vec![ConversationMessage::User { text: req.prompt }],
            },
            tools,
            callback,
        )
    }
    fn complete_conversation(
        &self,
        req: ConversationRequest,
        tools: &[ToolDefinition],
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        let messages = encode_messages(&req.messages, self.anthropic)?;
        let effort = meh_core::ReasoningEffort::from_u8(
            self.effort.load(std::sync::atomic::Ordering::Acquire),
        );
        let mut body = if self.anthropic {
            let mut max_tokens: u32 = 16_384;
            let mut body = json!({"model":req.model,"max_tokens":max_tokens,"stream":true,"messages":messages});
            if let Some(budget) = effort.anthropic_budget_tokens() {
                max_tokens = (budget + 8_192).max(16_384);
                body["max_tokens"] = json!(max_tokens);
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            }
            if let Some(system) = req.system_prompt {
                body["system"] = json!(system);
            }
            body
        } else {
            let mut messages = messages;
            if let Some(system) = req.system_prompt {
                messages.insert(0, json!({"role":"system","content":system}));
            }
            let mut body = json!({"model":req.model,"stream":true,"stream_options":{"include_usage":true},"messages":messages});
            if let Some(level) = effort.openai_api_value() {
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
        let path = if self.anthropic {
            "messages"
        } else {
            "chat/completions"
        };
        let response = self.response(
            self.request(reqwest::Method::POST, path)?
                .json(&body)
                .send()
                .map_err(|_| self.error("completion request failed"))?,
        )?;
        let mut out = CompletionResponse {
            text: String::new(),
            usage: TokenUsage::default(),
            provider_items: vec![],
            tool_calls: vec![],
        };
        let mut calls: BTreeMap<u64, ToolCall> = BTreeMap::new();
        let mut data = String::new();
        let mut finished = false;
        for line in BufReader::new(response).lines() {
            let line = line.map_err(|_| self.error("stream read failed"))?;
            if line.is_empty() {
                if !data.is_empty() {
                    finished |= data == "[DONE]"
                        || (self.anthropic
                            && serde_json::from_str::<Value>(&data)
                                .ok()
                                .is_some_and(|v| v["type"] == "message_stop"));
                    self.event(&data, &mut out, &mut calls, callback)?;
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
            finished |= data == "[DONE]"
                || (self.anthropic
                    && serde_json::from_str::<Value>(&data)
                        .ok()
                        .is_some_and(|v| v["type"] == "message_stop"));
            self.event(&data, &mut out, &mut calls, callback)?;
        }
        if !finished {
            return Err(self.error("stream ended before completion"));
        }
        out.tool_calls = calls.into_values().collect();
        Ok(out)
    }
    fn event(
        &self,
        data: &str,
        out: &mut CompletionResponse,
        calls: &mut BTreeMap<u64, ToolCall>,
        callback: &mut dyn FnMut(&str),
    ) -> Result<()> {
        if data == "[DONE]" {
            return Ok(());
        }
        let v: Value =
            serde_json::from_str(data).map_err(|_| self.error("invalid streaming event"))?;
        if v.get("error").is_some() || v["type"] == "error" {
            return Err(self.error("provider returned a streaming error"));
        }
        let text = if self.anthropic {
            v["delta"]["text"].as_str()
        } else {
            v["choices"][0]["delta"]["content"].as_str()
        };
        if let Some(text) = text {
            out.text.push_str(text);
            callback(text);
        }
        if self.anthropic {
            let i = v["index"].as_u64().unwrap_or(0);
            if v["type"] == "content_block_start" && v["content_block"]["type"] == "tool_use" {
                let c = calls.entry(i).or_default();
                c.id = v["content_block"]["id"].as_str().unwrap_or_default().into();
                c.name = v["content_block"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .into();
            }
            if let Some(part) = v["delta"]["partial_json"].as_str() {
                calls.entry(i).or_default().arguments.push_str(part);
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
            if let Some(items) = v["choices"][0]["delta"]["tool_calls"].as_array() {
                for item in items {
                    let c = calls
                        .entry(item["index"].as_u64().unwrap_or(0))
                        .or_default();
                    if let Some(s) = item["id"].as_str() {
                        c.id.push_str(s)
                    }
                    if let Some(s) = item["function"]["name"].as_str() {
                        c.name.push_str(s)
                    }
                    if let Some(s) = item["function"]["arguments"].as_str() {
                        c.arguments.push_str(s)
                    }
                }
            }
            let u = &v["usage"];
            if let Some(n) = u["prompt_tokens"].as_u64() {
                out.usage.input_tokens = n
            }
            if let Some(n) = u["completion_tokens"].as_u64() {
                out.usage.output_tokens = n
            }
        }
        Ok(())
    }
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
fn encode_messages(messages: &[ConversationMessage], anthropic: bool) -> Result<Vec<Value>> {
    if messages.is_empty() {
        return Err(MehError::Config(
            "conversation requires at least one message".into(),
        ));
    }
    let mut out: Vec<Value> = Vec::new();
    for message in messages {
        match message {
            ConversationMessage::User { text } => out.push(json!({"role":"user","content":text})),
            ConversationMessage::Assistant { text, tool_calls } => {
                if anthropic {
                    let mut content = Vec::new();
                    if !text.is_empty() {
                        content.push(json!({"type":"text","text":text}));
                    }
                    for call in tool_calls {
                        if call.id.is_empty() || call.name.is_empty() {
                            return Err(MehError::Config(
                                "tool calls require an id and name".into(),
                            ));
                        }
                        let input: Value = serde_json::from_str(&call.arguments).map_err(|_| {
                            MehError::Config("tool call arguments must be valid JSON".into())
                        })?;
                        if !input.is_object() {
                            return Err(MehError::Config(
                                "tool call arguments must be a JSON object".into(),
                            ));
                        }
                        content.push(
                            json!({"type":"tool_use","id":call.id,"name":call.name,"input":input}),
                        );
                    }
                    if content.is_empty() {
                        return Err(MehError::Config("assistant message is empty".into()));
                    }
                    out.push(json!({"role":"assistant","content":content}));
                } else {
                    let mut item = json!({"role":"assistant","content": if text.is_empty() && !tool_calls.is_empty() { Value::Null } else { json!(text) }});
                    if !tool_calls.is_empty() {
                        if tool_calls.iter().any(|c| {
                            c.id.is_empty()
                                || c.name.is_empty()
                                || serde_json::from_str::<Value>(&c.arguments)
                                    .ok()
                                    .is_none_or(|v| !v.is_object())
                        }) {
                            return Err(MehError::Config("invalid tool call".into()));
                        }
                        item["tool_calls"] = json!(tool_calls.iter().map(|call| json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}})).collect::<Vec<_>>());
                    }
                    out.push(item);
                }
            }
            ConversationMessage::ProviderItems { .. } => {
                return Err(MehError::Config(
                    "provider-specific conversation items cannot be used with this adapter".into(),
                ))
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
                    let block = json!({"type":"tool_result","tool_use_id":tool_call_id,"content":content,"is_error":is_error});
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
                self.0.complete(request, &[], &mut callback)
            }
            /// Stream a structured conversation while preserving tool calls and results.
            pub fn complete_conversation_stream(
                &self,
                request: ConversationRequest,
                tools: &[ToolDefinition],
                mut callback: impl FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0.complete_conversation(request, tools, &mut callback)
            }
            /// Stream text while supplying tool definitions to the provider.
            pub fn complete_stream_with_tools(
                &self,
                request: CompletionRequest,
                tools: &[ToolDefinition],
                mut callback: impl FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0.complete(request, tools, &mut callback)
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
                self.0.complete(request, &[], callback)
            }
            fn complete_conversation_streamed(
                &self,
                request: ConversationRequest,
                tools: &[ToolDefinition],
                callback: &mut dyn FnMut(&str),
            ) -> Result<CompletionResponse> {
                self.0.complete_conversation(request, tools, callback)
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
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        self.0
            .complete_conversation_streamed(request, tools, callback)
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
        callback: &mut dyn FnMut(&str),
    ) -> Result<CompletionResponse> {
        self.0
            .complete_conversation_streamed(request, tools, callback)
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
        let response = response.into();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let h = thread::spawn(move || {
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
            String::from_utf8(bytes).unwrap()
        });
        (url, h)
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
                        delta_tx.send(delta.to_owned()).unwrap();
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
    fn rejects_invalid_history_without_network() {
        let bad = vec![ConversationMessage::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "id".into(),
                name: "tool".into(),
                arguments: "broken".into(),
            }],
        }];
        assert!(encode_messages(&bad, true).is_err());
        assert!(encode_messages(&bad, false).is_err());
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
