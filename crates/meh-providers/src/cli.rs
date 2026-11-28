//! Non-interactive command-line provider adapters.
use crate::{CompletionRequest, CompletionResponse, ProviderAdapter};
use meh_core::{MehError, ModelInfo, ProviderConfig, ProviderStatus, Result, TokenUsage};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Substitute placeholders within each argument, without interpreting shell syntax.
pub fn render_arguments(args: &[String], request: &CompletionRequest) -> Vec<String> {
    let has_system_slot = args.iter().any(|arg| arg.contains("{{system_prompt}}"));
    let prompt = match (&request.system_prompt, has_system_slot) {
        (Some(system), false) if !system.is_empty() => format!("{system}\n\n{}", request.prompt),
        _ => request.prompt.clone(),
    };
    args.iter()
        .map(|arg| {
            // Replace template tokens without re-interpreting text from a prior substitution.
            let mut rendered = String::new();
            let mut rest = arg.as_str();
            while let Some(start) = rest.find("{{") {
                rendered.push_str(&rest[..start]);
                rest = &rest[start..];
                let replacements = [
                    ("{{prompt}}", prompt.as_str()),
                    ("{{model}}", request.model.as_str()),
                    (
                        "{{system_prompt}}",
                        request.system_prompt.as_deref().unwrap_or(""),
                    ),
                ];
                if let Some((token, value)) = replacements
                    .iter()
                    .find(|(token, _)| rest.starts_with(token))
                {
                    rendered.push_str(value);
                    rest = &rest[token.len()..];
                } else {
                    rendered.push_str("{{");
                    rest = &rest[2..];
                }
            }
            rendered.push_str(rest);
            rendered
        })
        .collect()
}

fn model(id: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        display_name: None,
        context_window: None,
        supports_tools: false,
        supports_vision: false,
        supports_reasoning: false,
    }
}
fn failure(config: &ProviderConfig, message: &str) -> MehError {
    MehError::ProviderUnavailable {
        provider: config.id.clone(),
        message: message.into(),
    }
}
fn run(
    config: &ProviderConfig,
    default: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<String> {
    run_in_directory(config, default, args, stdin, None)
}
fn run_in_directory(
    config: &ProviderConfig,
    default: &str,
    args: &[String],
    stdin: Option<&str>,
    cwd: Option<&Path>,
) -> Result<String> {
    let mut command = Command::new(config.command.as_deref().unwrap_or(default));
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command
        .spawn()
        .map_err(|_| failure(config, "failed to start CLI"))?;
    if let Some(input) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input.as_bytes())
                .map_err(|_| failure(config, "failed to write CLI input"))?;
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|_| failure(config, "failed to read CLI output"))?;
    if !output.status.success() {
        return Err(failure(
            config,
            &format!("CLI exited with {}", output.status),
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| failure(config, "CLI output was not UTF-8"))
}
fn generic_response(text: String) -> CompletionResponse {
    CompletionResponse {
        text,
        usage: TokenUsage::default(),
        provider_items: vec![],
        tool_calls: Vec::new(),
    }
}

/// Parse Claude CLI stream-json events, preserving the final usage and result.
pub fn parse_claude_stream(provider: &str, stream: &str) -> Result<CompletionResponse> {
    let mut response = generic_response(String::new());
    let mut final_result = None;
    for line in stream.lines().filter(|l| !l.trim().is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|_| MehError::ProviderUnavailable {
                provider: provider.into(),
                message: "invalid Claude stream-json event".into(),
            })?;
        if value["is_error"].as_bool() == Some(true) || value["type"] == "error" {
            return Err(MehError::ProviderUnavailable {
                provider: provider.into(),
                message: "Claude CLI returned an error".into(),
            });
        }
        if value["type"] == "stream_event" {
            if let Some(text) = value["event"]["delta"]["text"].as_str() {
                response.text.push_str(text);
            }
        }
        if value["type"] == "result" {
            final_result = value["result"].as_str().map(str::to_owned);
            let usage = &value["usage"];
            response.usage.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
            response.usage.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
            response.usage.cache_read_tokens =
                usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
            response.usage.cache_write_tokens =
                usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        }
    }
    response.text = final_result.ok_or_else(|| MehError::ProviderUnavailable {
        provider: provider.into(),
        message: "Claude stream ended before result".into(),
    })?;
    Ok(response)
}

pub struct GenericCliAdapter {
    config: ProviderConfig,
}
impl GenericCliAdapter {
    pub fn new(config: ProviderConfig) -> Self {
        Self { config }
    }
}
impl GenericCliAdapter {
    fn complete_with_directory(
        &self,
        request: CompletionRequest,
        cwd: Option<&Path>,
    ) -> Result<CompletionResponse> {
        if self.config.command.as_deref().is_none_or(str::is_empty) {
            return Err(failure(&self.config, "CLI command is not configured"));
        }
        let args = render_arguments(&self.config.args, &request);
        Ok(generic_response(run_in_directory(
            &self.config,
            "",
            &args,
            None,
            cwd,
        )?))
    }
}
impl ProviderAdapter for GenericCliAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
    fn health_check(&self) -> Result<ProviderStatus> {
        if !self.config.enabled {
            return Ok(ProviderStatus::Disabled);
        }
        // Avoid invoking arbitrary commands just to probe them.
        if self.config.command.as_deref().is_none_or(str::is_empty) {
            return Err(failure(&self.config, "CLI command is not configured"));
        }
        Ok(ProviderStatus::Ready)
    }
    fn list_models(&self) -> Result<Vec<ModelInfo>> {
        Ok(self
            .config
            .default_model
            .as_deref()
            .map(model)
            .into_iter()
            .collect())
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.complete_with_directory(request, None)
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> Result<CompletionResponse> {
        self.complete_with_directory(request, Some(directory))
    }
}

pub struct ClaudeCliAdapter {
    config: ProviderConfig,
    usage_client: crate::reset_credits::ClaudeUsageClient,
}
impl ClaudeCliAdapter {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            config,
            usage_client: crate::reset_credits::ClaudeUsageClient::new(),
        }
    }
    pub fn with_usage_client(mut self, client: crate::reset_credits::ClaudeUsageClient) -> Self {
        self.usage_client = client;
        self
    }
}
impl crate::UsageTracker for ClaudeCliAdapter {
    fn fetch_usage(&self) -> Result<meh_core::UsageSnapshot> {
        self.usage_client.fetch_usage(&self.config.id)
    }
    fn use_reset_ticket(&self, ticket_id: &str) -> Result<meh_core::UsageSnapshot> {
        self.usage_client.consume(&self.config.id, ticket_id)?;
        Ok(crate::reset_credits::snapshot_after_reset(
            &self.config.id,
            self.fetch_usage(),
        ))
    }
}
impl ClaudeCliAdapter {
    fn complete_with_directory(
        &self,
        request: CompletionRequest,
        cwd: Option<&Path>,
    ) -> Result<CompletionResponse> {
        let mut args = vec![
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--model".into(),
            request.model,
        ];
        if let Some(system) = request.system_prompt {
            args.extend(["--system-prompt".into(), system]);
        }
        args.extend(self.config.args.clone());
        let output = run_in_directory(&self.config, "claude", &args, Some(&request.prompt), cwd)?;
        parse_claude_stream(&self.config.id, &output)
    }
}
impl ProviderAdapter for ClaudeCliAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
    fn health_check(&self) -> Result<ProviderStatus> {
        if !self.config.enabled {
            return Ok(ProviderStatus::Disabled);
        }
        run(&self.config, "claude", &["--version".into()], None)?;
        Ok(ProviderStatus::Ready)
    }
    fn list_models(&self) -> Result<Vec<ModelInfo>> {
        Ok(self
            .config
            .default_model
            .as_deref()
            .map(model)
            .into_iter()
            .collect())
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.complete_with_directory(request, None)
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> Result<CompletionResponse> {
        self.complete_with_directory(request, Some(directory))
    }
}

pub struct CodexCliAdapter {
    config: ProviderConfig,
    usage_client: crate::reset_credits::CodexUsageClient,
    codex_home: std::path::PathBuf,
}
impl CodexCliAdapter {
    pub fn new(config: ProviderConfig) -> Self {
        use crate::reset_credits::{env_path, home_dir};
        // Left empty when no home exists, so `auth.json` is never read from the cwd.
        let codex_home = env_path("CODEX_HOME")
            .or_else(|| home_dir().map(|home| home.join(".codex")))
            .unwrap_or_default();
        Self {
            config,
            usage_client: crate::reset_credits::CodexUsageClient::new(),
            codex_home,
        }
    }
    pub fn with_usage_client(mut self, client: crate::reset_credits::CodexUsageClient) -> Self {
        self.usage_client = client;
        self
    }
    pub fn with_codex_home(mut self, home: impl Into<std::path::PathBuf>) -> Self {
        self.codex_home = home.into();
        self
    }
    fn usage_auth(&self) -> Result<(String, Option<String>)> {
        if self.codex_home.as_os_str().is_empty() {
            return Err(failure(&self.config, "Codex sign-in required"));
        }
        let bytes = std::fs::read(self.codex_home.join("auth.json"))
            .map_err(|_| failure(&self.config, "Codex sign-in required"))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| failure(&self.config, "invalid Codex credentials"))?;
        let token = value["tokens"]["access_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| failure(&self.config, "Codex sign-in required"))?
            .to_owned();
        Ok((
            token,
            value["tokens"]["account_id"].as_str().map(str::to_owned),
        ))
    }
}
impl crate::UsageTracker for CodexCliAdapter {
    fn fetch_usage(&self) -> Result<meh_core::UsageSnapshot> {
        let (token, account) = self.usage_auth()?;
        self.usage_client.fetch_usage(
            &self.config.id,
            &token,
            account.as_deref(),
            time::OffsetDateTime::now_utc().unix_timestamp(),
        )
    }
    fn use_reset_ticket(&self, ticket_id: &str) -> Result<meh_core::UsageSnapshot> {
        let (token, account) = self.usage_auth()?;
        self.usage_client
            .consume(&self.config.id, &token, account.as_deref(), ticket_id)?;
        Ok(crate::reset_credits::snapshot_after_reset(
            &self.config.id,
            self.fetch_usage(),
        ))
    }
}
impl CodexCliAdapter {
    fn complete_with_directory(
        &self,
        request: CompletionRequest,
        cwd: Option<&Path>,
    ) -> Result<CompletionResponse> {
        let mut args = vec!["exec".into(), "--model".into(), request.model, "-".into()];
        args.extend(self.config.args.clone());
        let prompt = match request.system_prompt {
            Some(system) => format!("{system}\n\n{}", request.prompt),
            None => request.prompt,
        };
        Ok(generic_response(run_in_directory(
            &self.config,
            "codex",
            &args,
            Some(&prompt),
            cwd,
        )?))
    }
}
impl ProviderAdapter for CodexCliAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
    fn health_check(&self) -> Result<ProviderStatus> {
        if !self.config.enabled {
            return Ok(ProviderStatus::Disabled);
        }
        match run(
            &self.config,
            "codex",
            &["login".into(), "status".into()],
            None,
        ) {
            Ok(_) => Ok(ProviderStatus::Ready),
            Err(_) => Ok(ProviderStatus::AuthExpired {
                reason: "Codex login status unavailable".into(),
            }),
        }
    }
    fn list_models(&self) -> Result<Vec<ModelInfo>> {
        Ok(self
            .config
            .default_model
            .as_deref()
            .map(model)
            .into_iter()
            .collect())
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.complete_with_directory(request, None)
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> Result<CompletionResponse> {
        self.complete_with_directory(request, Some(directory))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn templating_keeps_prompt_as_one_argument() {
        let r = CompletionRequest {
            model: "model".into(),
            system_prompt: None,
            prompt: "hello; $(bad)".into(),
        };
        assert_eq!(
            render_arguments(&["--model={{model}}".into(), "{{prompt}}".into()], &r),
            vec!["--model=model", "hello; $(bad)"]
        );
    }
    #[test]
    fn generic_cli_receives_system_context_without_reinterpreting_values() {
        let request = CompletionRequest {
            model: "model".into(),
            system_prompt: Some("rules {{model}}".into()),
            prompt: "hello {{model}}".into(),
        };
        assert_eq!(
            render_arguments(&["{{prompt}}".into()], &request),
            vec!["rules {{model}}\n\nhello {{model}}"]
        );
        assert_eq!(
            render_arguments(&["{{system_prompt}}".into(), "{{prompt}}".into()], &request),
            vec!["rules {{model}}", "hello {{model}}"]
        );
    }
    #[test]
    fn parses_claude_result_and_usage() {
        let stream = "{\"type\":\"stream_event\",\"event\":{\"delta\":{\"text\":\"hi\"}}}\n{\"type\":\"result\",\"result\":\"hi there\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}\n";
        let result = parse_claude_stream("claude", stream).unwrap();
        assert_eq!(result.text, "hi there");
        assert_eq!(result.usage.input_tokens, 3);
        assert_eq!(result.usage.output_tokens, 2);
    }
}
