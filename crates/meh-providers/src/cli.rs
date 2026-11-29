//! Non-interactive and interactive-protocol command-line provider adapters.
//!
//! - `ClaudeCliAdapter`: streams `claude -p --output-format stream-json --verbose --include-partial-messages`,
//!   preserves multi-turn sessions via `--resume <session_id>`, honors live `PermissionPolicy`
//!   (`bypassPermissions` in Full Access, or bidirectional `--permission-prompt-tool stdio`
//!   forwarding `can_use_tool` to Meow Harness's approval card in Ask / Auto Approve / Plan),
//!   passes `--effort <level>` and `--append-system-prompt`, emits live tool cards, and kills
//!   the subprocess process group immediately on cancellation.
//! - `CodexCliAdapter`: streams `codex exec --json --skip-git-repo-check` and preserves multi-turn
//!   threads via `codex exec resume <thread_id>`, maps `PermissionPolicy` to sandbox/approval flags,
//!   passes `-c model_reasoning_effort=...`, emits live tool cards and token usage, and kills the
//!   subprocess tree on cancellation.

use crate::{CompletionRequest, CompletionResponse, NativeTurnContext, ProviderAdapter};
use meh_core::{
    CliToolMode, MehError, ModelInfo, PermissionDecision, PermissionMode, PermissionPolicy,
    ProviderConfig, ProviderStatus, ReasoningEffort, Result, TokenUsage, ToolPermissionOverride,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::Duration;

const STDERR_CAP: usize = 8 * 1024;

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
    meh_core::model_info(id)
}

fn cli_models_with_defaults(config: &ProviderConfig) -> Vec<ModelInfo> {
    let mut models = Vec::new();
    if let Some(default) = config
        .default_model
        .as_deref()
        .filter(|m| !m.trim().is_empty())
    {
        models.push(model(default.trim()));
    }
    for candidate in meh_core::default_models_for_kind(config.kind) {
        if !models.iter().any(|existing| existing.id == candidate.id) {
            models.push(candidate);
        }
    }
    models
}

pub(crate) fn failure(config: &ProviderConfig, message: &str) -> MehError {
    MehError::ProviderUnavailable {
        provider: config.id.clone(),
        message: message.into(),
    }
}

pub(crate) fn looks_like_rate_limit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("5-hour limit")
        || lower.contains("5 hour limit")
        || lower.contains("out of usage credits")
        || lower.contains("usage limit")
}

pub(crate) fn trim_error_snippet(raw: &str) -> String {
    let cleaned: String = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    if cleaned.chars().count() > 360 {
        let mut s: String = cleaned.chars().take(360).collect();
        s.push('…');
        s
    } else {
        cleaned
    }
}

pub(crate) fn kill_process_tree(pid: u32) {
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-TERM", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    #[cfg(unix)]
    {
        thread::sleep(Duration::from_millis(80));
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Guard that stops a background cancellation watcher thread once the child finishes.
struct CancelWatch {
    done: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl CancelWatch {
    fn spawn(pid: u32, cancel: Option<&AtomicBool>) -> Option<Self> {
        // We cannot hold a borrowed `&AtomicBool` in a `'static` thread, so callers pass an
        // owned poll or we rely on per-line cancellation plus a short-lived stop flag.
        let _ = (pid, cancel);
        None
    }
}

impl Drop for CancelWatch {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub(crate) fn spawn_stderr_collector(
    stderr: Option<std::process::ChildStderr>,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let Some(mut err) = stderr else {
            return String::new();
        };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        while let Ok(n @ 1..) = err.read(&mut chunk) {
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > STDERR_CAP {
                let excess = buf.len() - STDERR_CAP;
                buf.drain(..excess);
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

pub(crate) fn spawn_command(
    config: &ProviderConfig,
    default: &str,
    args: &[String],
    cwd: Option<&Path>,
    piped_stdin: bool,
) -> Result<Child> {
    let program = config.command.as_deref().unwrap_or(default);
    let mut command = Command::new(program);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if piped_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .spawn()
        .map_err(|err| failure(config, &format!("failed to start '{program}': {err}")))
}

fn run(
    config: &ProviderConfig,
    default: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<String> {
    run_in_directory(config, default, args, stdin, None, None)
}

fn run_in_directory(
    config: &ProviderConfig,
    default: &str,
    args: &[String],
    stdin: Option<&str>,
    cwd: Option<&Path>,
    cancel: Option<&AtomicBool>,
) -> Result<String> {
    let mut child = spawn_command(config, default, args, cwd, stdin.is_some())?;
    let pid = child.id();
    if let Some(input) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input.as_bytes())
                .map_err(|_| failure(config, "failed to write CLI input"))?;
        }
    }
    let stderr_handle = spawn_stderr_collector(child.stderr.take());
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| failure(config, "missing CLI stdout pipe"))?;
    let stdout_handle = thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let status = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            kill_process_tree(pid);
            let _ = child.wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(MehError::Interrupted);
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|_| failure(config, "failed to wait on CLI"))?
        {
            break status;
        }
        thread::sleep(Duration::from_millis(25));
    };
    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_text = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        let snippet = trim_error_snippet(&stderr_text);
        if looks_like_rate_limit(&snippet) {
            return Err(MehError::RateLimited {
                provider: config.id.clone(),
                retry_after_secs: None,
                message: snippet,
            });
        }
        let msg = if snippet.is_empty() {
            format!("CLI exited with {status}")
        } else {
            format!("CLI exited with {status}: {snippet}")
        };
        return Err(failure(config, &msg));
    }
    String::from_utf8(stdout_bytes).map_err(|_| failure(config, "CLI output was not UTF-8"))
}

fn generic_response(text: String) -> CompletionResponse {
    CompletionResponse {
        text,
        usage: TokenUsage::default(),
        provider_items: vec![],
        tool_calls: Vec::new(),
    }
}

/// Map a Claude Code built-in or MCP tool name against Meow Harness's `PermissionPolicy`.
pub fn claude_tool_decision(policy: &PermissionPolicy, tool_name: &str) -> PermissionDecision {
    match policy.override_for_key(tool_name) {
        ToolPermissionOverride::Allow => return PermissionDecision::Allow,
        ToolPermissionOverride::Deny => return PermissionDecision::Deny,
        ToolPermissionOverride::Ask => return PermissionDecision::Ask,
        ToolPermissionOverride::Inherit => {}
    }
    match tool_name {
        "Read" => policy.decision_for_key("read_file"),
        "Glob" => policy.decision_for_key("glob"),
        "Grep" => policy.decision_for_key("grep"),
        "WebSearch" | "WebFetch" => policy.decision_for_key("web_search"),
        "Edit" | "MultiEdit" | "NotebookEdit" => policy.decision_for_key("edit_file"),
        "Write" => policy.decision_for_key("write_file"),
        "Bash" | "PowerShell" => policy.decision_for_key("shell"),
        "Task" | "Agent" | "SendMessage" | "ListAgents" | "TaskStop" => {
            policy.decision_for_key("spawn_subagent")
        }
        "ToolSearch" | "Skill" | "TodoWrite" | "EnterPlanMode" | "ExitPlanMode" => {
            PermissionDecision::Allow
        }
        name if name.starts_with("mcp__") => policy.external_decision(),
        _ => match policy.mode {
            PermissionMode::FullAccess => PermissionDecision::Allow,
            PermissionMode::AutoApprove | PermissionMode::Ask => PermissionDecision::Ask,
        },
    }
}

pub(crate) fn is_pure_full_access(policy: &PermissionPolicy) -> bool {
    let allows = |v: ToolPermissionOverride| {
        matches!(
            v,
            ToolPermissionOverride::Inherit | ToolPermissionOverride::Allow
        )
    };
    policy.mode == PermissionMode::FullAccess
        && policy.tool_overrides.values().copied().all(allows)
        && allows(policy.external_tools)
        && allows(policy.acp_tools)
}

fn is_plan_read_only(policy: &PermissionPolicy) -> bool {
    policy.decision_for_key("edit_file") == PermissionDecision::Deny
        && policy.decision_for_key("write_file") == PermissionDecision::Deny
        && policy.decision_for_key("shell") == PermissionDecision::Deny
}

/// Temporary `0o600` MCP JSON file passed to `claude --mcp-config <path>` so MCP
/// environment variables or headers never appear in process argv (`/proc/<pid>/cmdline`).
struct EphemeralMcpFile {
    path: std::path::PathBuf,
}

impl EphemeralMcpFile {
    fn create(json: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("meh-mcp-{}.json", uuid::Uuid::new_v4()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path)?;
        file.write_all(json.as_bytes())?;
        file.flush()?;
        Ok(Self { path })
    }

    fn as_str(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for EphemeralMcpFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Build the CLI argument list for `ClaudeCliAdapter`.
#[allow(clippy::too_many_arguments)]
pub fn build_claude_args(
    config: &ProviderConfig,
    request: &CompletionRequest,
    policy: &PermissionPolicy,
    effort: ReasoningEffort,
    cli_tool_mode: CliToolMode,
    mcp_config: Option<&str>,
    resume_session_id: Option<&str>,
    use_stdio_control: bool,
) -> Vec<String> {
    let mut args = vec![
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--include-partial-messages".into(),
        "--model".into(),
        request.model.clone(),
    ];
    match cli_tool_mode {
        CliToolMode::Native => {
            args.extend(["--tools".into(), "default".into()]);
        }
        CliToolMode::Hybrid => {
            args.extend(["--tools".into(), "default".into()]);
            if let Some(cfg) = mcp_config.filter(|s| !s.trim().is_empty()) {
                args.extend(["--mcp-config".into(), cfg.to_string()]);
            }
        }
        CliToolMode::MehOnly => {
            args.extend([
                "--tools".into(),
                String::new(),
                "--strict-mcp-config".into(),
            ]);
            if let Some(cfg) = mcp_config.filter(|s| !s.trim().is_empty()) {
                args.extend(["--mcp-config".into(), cfg.to_string()]);
            }
        }
    }
    if use_stdio_control {
        args.extend([
            "--input-format".into(),
            "stream-json".into(),
            "--permission-prompt-tool".into(),
            "stdio".into(),
        ]);
        let mode = if is_plan_read_only(policy) {
            "plan"
        } else if policy.mode == PermissionMode::AutoApprove
            && policy.decision_for_key("edit_file") == PermissionDecision::Allow
            && policy.decision_for_key("write_file") == PermissionDecision::Allow
        {
            "acceptEdits"
        } else {
            "default"
        };
        args.extend(["--permission-mode".into(), mode.into()]);
    } else {
        args.extend([
            "--permission-mode".into(),
            "bypassPermissions".into(),
            "--dangerously-skip-permissions".into(),
        ]);
    }
    if let Some(level) = effort.claude_cli_value() {
        args.extend(["--effort".into(), level.into()]);
    }
    if let Some(session_id) = resume_session_id.filter(|s| !s.is_empty()) {
        args.extend(["--resume".into(), session_id.to_string()]);
    } else if let Some(system) = request
        .system_prompt
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        args.extend(["--append-system-prompt".into(), system.to_string()]);
    }
    args.extend(config.args.clone());
    args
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
            let detail = value["result"]
                .as_str()
                .or_else(|| value["error"]["message"].as_str())
                .or_else(|| value["message"].as_str())
                .unwrap_or("Claude CLI returned an error");
            if looks_like_rate_limit(detail) {
                return Err(MehError::RateLimited {
                    provider: provider.into(),
                    retry_after_secs: None,
                    message: detail.to_string(),
                });
            }
            return Err(MehError::ProviderUnavailable {
                provider: provider.into(),
                message: detail.to_string(),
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

fn is_safe_toml_key(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Append Codex `-c mcp_servers.<name>.*` overrides from a `{"mcpServers": {...}}` JSON blob.
/// Never places env-var or HTTP header values on argv so secrets cannot leak via process lists.
fn append_codex_mcp_overrides(args: &mut Vec<String>, mcp_config_json: &str) {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(mcp_config_json) else {
        return;
    };
    let Some(servers) = parsed.get("mcpServers").and_then(|v| v.as_object()) else {
        return;
    };
    for (name, server) in servers {
        if !is_safe_toml_key(name) {
            continue;
        }
        if let Some(cmd) = server.get("command").and_then(|v| v.as_str()) {
            if let Ok(quoted) = serde_json::to_string(cmd) {
                args.extend(["-c".into(), format!("mcp_servers.{name}.command={quoted}")]);
            }
            if let Some(raw_args) = server.get("args").and_then(|v| v.as_array()) {
                let strs: Vec<&str> = raw_args.iter().filter_map(|v| v.as_str()).collect();
                if let Ok(encoded) = serde_json::to_string(&strs) {
                    args.extend(["-c".into(), format!("mcp_servers.{name}.args={encoded}")]);
                }
            }
        } else if let Some(url) = server.get("url").and_then(|v| v.as_str()) {
            if let Ok(quoted) = serde_json::to_string(url) {
                args.extend(["-c".into(), format!("mcp_servers.{name}.url={quoted}")]);
            }
        }
    }
}

/// Build the CLI argument list for `CodexCliAdapter` (fresh or `resume <thread_id>`).
pub fn build_codex_args(
    config: &ProviderConfig,
    model_id: &str,
    policy: &PermissionPolicy,
    effort: ReasoningEffort,
    cli_tool_mode: CliToolMode,
    mcp_config_json: Option<&str>,
    resume_thread_id: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["exec".into()];
    if resume_thread_id.is_some() {
        args.push("resume".into());
    }
    args.extend([
        "--json".into(),
        "--skip-git-repo-check".into(),
        "--model".into(),
        model_id.to_string(),
    ]);
    if let Some(level) = effort.codex_cli_value() {
        args.extend(["-c".into(), format!("model_reasoning_effort=\"{level}\"")]);
    }
    if cli_tool_mode == CliToolMode::MehOnly {
        // Restrict Codex's built-in workspace/shell tools to read-only so meh MCP tools lead.
        if resume_thread_id.is_some() {
            args.extend(["-c".into(), "sandbox_mode=\"read-only\"".into()]);
        } else {
            args.extend(["--sandbox".into(), "read-only".into()]);
        }
    } else if is_pure_full_access(policy) {
        args.push("--dangerously-bypass-approvals-and-sandbox".into());
    } else if policy.mode == PermissionMode::AutoApprove
        && policy.decision_for_key("edit_file") == PermissionDecision::Allow
    {
        if resume_thread_id.is_some() {
            args.extend([
                "-c".into(),
                "sandbox_mode=\"workspace-write\"".into(),
                "-c".into(),
                "approval_policy=\"never\"".into(),
            ]);
        } else {
            args.extend([
                "--sandbox".into(),
                "workspace-write".into(),
                "--approve-for-me".into(),
            ]);
        }
    } else if resume_thread_id.is_some() {
        args.extend(["-c".into(), "sandbox_mode=\"read-only\"".into()]);
    } else {
        args.extend(["--sandbox".into(), "read-only".into()]);
    }
    if matches!(cli_tool_mode, CliToolMode::Hybrid | CliToolMode::MehOnly) {
        if let Some(json) = mcp_config_json.filter(|s| !s.trim().is_empty()) {
            append_codex_mcp_overrides(&mut args, json);
        }
    }
    args.extend(config.args.clone());
    if let Some(tid) = resume_thread_id {
        args.push(tid.to_string());
    }
    args.push("-".into());
    args
}

pub struct GenericCliAdapter {
    config: ProviderConfig,
}
impl GenericCliAdapter {
    pub fn new(config: ProviderConfig) -> Self {
        Self { config }
    }
    fn complete_with_directory(
        &self,
        request: CompletionRequest,
        cwd: Option<&Path>,
        cancel: Option<&AtomicBool>,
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
            cancel,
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
        Ok(cli_models_with_defaults(&self.config))
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.complete_with_directory(request, None, None)
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> Result<CompletionResponse> {
        self.complete_with_directory(request, Some(directory), None)
    }
    fn complete_native_turn(
        &self,
        request: CompletionRequest,
        ctx: &mut NativeTurnContext<'_>,
    ) -> Result<CompletionResponse> {
        let response = self.complete_with_directory(request, ctx.cwd, ctx.cancel)?;
        if !response.text.is_empty() {
            (ctx.on_text)(&response.text);
        }
        Ok(response)
    }
}

pub struct ClaudeCliAdapter {
    config: ProviderConfig,
    usage_client: crate::reset_credits::ClaudeUsageClient,
    session_id: Mutex<Option<String>>,
    effort: AtomicU8,
}
impl ClaudeCliAdapter {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            config,
            usage_client: crate::reset_credits::ClaudeUsageClient::new(),
            session_id: Mutex::new(None),
            effort: AtomicU8::new(ReasoningEffort::Auto.as_u8()),
        }
    }
    pub fn with_usage_client(mut self, client: crate::reset_credits::ClaudeUsageClient) -> Self {
        self.usage_client = client;
        self
    }
    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|g| g.clone())
    }

    fn effective_effort(&self, override_effort: ReasoningEffort) -> ReasoningEffort {
        if override_effort != ReasoningEffort::Auto {
            override_effort
        } else {
            ReasoningEffort::from_u8(self.effort.load(Ordering::Acquire))
        }
    }

    fn run_claude_turn(
        &self,
        request: &CompletionRequest,
        ctx: &mut NativeTurnContext<'_>,
        resume_id: Option<&str>,
    ) -> Result<(CompletionResponse, Option<String>, bool)> {
        let use_stdio_control = !is_pure_full_access(ctx.policy);
        let effort = self.effective_effort(ctx.effort);
        let mcp_file = if matches!(
            ctx.cli_tool_mode,
            CliToolMode::Hybrid | CliToolMode::MehOnly
        ) {
            ctx.mcp_config_json
                .filter(|s| !s.trim().is_empty())
                .map(|json| {
                    EphemeralMcpFile::create(json)
                        .map_err(|_| failure(&self.config, "failed to stage MCP config for Claude"))
                })
                .transpose()?
        } else {
            None
        };
        let mcp_path = mcp_file.as_ref().map(EphemeralMcpFile::as_str);
        let args = build_claude_args(
            &self.config,
            request,
            ctx.policy,
            effort,
            ctx.cli_tool_mode,
            mcp_path.as_deref(),
            resume_id,
            use_stdio_control,
        );
        let mut child = spawn_command(&self.config, "claude", &args, ctx.cwd, true)?;
        let pid = child.id();
        let _watch = CancelWatch::spawn(pid, ctx.cancel);
        let stderr_handle = spawn_stderr_collector(child.stderr.take());
        let mut stdin_pipe = child.stdin.take();

        if use_stdio_control {
            let msg = serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": request.prompt,
                }
            });
            if let Some(pipe) = stdin_pipe.as_mut() {
                writeln!(pipe, "{msg}")
                    .and_then(|_| pipe.flush())
                    .map_err(|_| failure(&self.config, "failed to write Claude stream input"))?;
            }
        } else if let Some(mut pipe) = stdin_pipe.take() {
            pipe.write_all(request.prompt.as_bytes())
                .map_err(|_| failure(&self.config, "failed to write Claude prompt"))?;
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure(&self.config, "missing Claude stdout pipe"))?;
        let (line_tx, line_rx) = std::sync::mpsc::channel::<Option<String>>();
        let reader_handle = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if line_tx.send(Some(l)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = line_tx.send(None);
        });

        let mut response = generic_response(String::new());
        let mut captured_session_id: Option<String> = None;
        let mut final_result: Option<String> = None;
        let mut streamed_any = false;
        let mut streamed_since_tool = false;
        let mut stream_error: Option<MehError> = None;

        loop {
            if ctx.cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                drop(stdin_pipe.take());
                kill_process_tree(pid);
                let _ = child.wait();
                let _ = reader_handle.join();
                let _ = stderr_handle.join();
                return Err(MehError::Interrupted);
            }
            let line = match line_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if let Some(sid) = value["session_id"].as_str().filter(|s| !s.is_empty()) {
                captured_session_id = Some(sid.to_string());
            }

            match value["type"].as_str().unwrap_or("") {
                "control_request" => {
                    if let Some(req_id) = value["request_id"].as_str() {
                        let req = &value["request"];
                        let subtype = req["subtype"].as_str().unwrap_or("");
                        if subtype == "can_use_tool" {
                            let tool_name = req["tool_name"].as_str().unwrap_or("tool");
                            let tool_input = &req["input"];
                            let decision = claude_tool_decision(ctx.policy, tool_name);
                            let allowed = match decision {
                                PermissionDecision::Allow => true,
                                PermissionDecision::Deny => false,
                                PermissionDecision::Ask => {
                                    (ctx.on_status)(&format!("Awaiting approval: {tool_name}"));
                                    let pretty = serde_json::to_string_pretty(tool_input)
                                        .unwrap_or_else(|_| tool_input.to_string());
                                    (ctx.approve)(tool_name, &pretty)
                                }
                            };
                            if ctx.cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                                drop(stdin_pipe.take());
                                kill_process_tree(pid);
                                let _ = child.wait();
                                let _ = reader_handle.join();
                                let _ = stderr_handle.join();
                                return Err(MehError::Interrupted);
                            }
                            let control_resp = if allowed {
                                serde_json::json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "success",
                                        "request_id": req_id,
                                        "response": {
                                            "behavior": "allow",
                                            "updatedInput": tool_input,
                                        }
                                    }
                                })
                            } else {
                                serde_json::json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "success",
                                        "request_id": req_id,
                                        "response": {
                                            "behavior": "deny",
                                            "message": "Denied by Meow Harness permission policy",
                                        }
                                    }
                                })
                            };
                            if let Some(pipe) = stdin_pipe.as_mut() {
                                let _ = writeln!(pipe, "{control_resp}");
                                let _ = pipe.flush();
                            }
                        }
                    }
                }
                "stream_event" => {
                    let event = &value["event"];
                    let delta = &event["delta"];
                    if delta["type"].as_str() == Some("text_delta") || delta["text"].is_string() {
                        if let Some(text) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                            if !streamed_any {
                                (ctx.on_status)("Responding…");
                            }
                            streamed_any = true;
                            streamed_since_tool = true;
                            response.text.push_str(text);
                            (ctx.on_text)(text);
                        }
                    } else if delta["type"].as_str() == Some("thinking_delta") {
                        (ctx.on_status)("Thinking…");
                    }
                }
                "assistant" => {
                    if let Some(blocks) = value["message"]["content"].as_array() {
                        for block in blocks {
                            if block["type"].as_str() == Some("tool_use") {
                                let name = block["name"].as_str().unwrap_or("tool");
                                let raw_args = serde_json::to_string(&block["input"])
                                    .unwrap_or_else(|_| "{}".into());
                                (ctx.on_status)(&format!("Running tool: {name}"));
                                (ctx.on_tool)(name, &raw_args);
                                streamed_since_tool = false;
                            }
                        }
                    }
                }
                "error" => {
                    let msg = value["error"]["message"]
                        .as_str()
                        .or_else(|| value["message"].as_str())
                        .unwrap_or("Claude CLI returned an error");
                    stream_error = Some(if looks_like_rate_limit(msg) {
                        MehError::RateLimited {
                            provider: self.config.id.clone(),
                            retry_after_secs: None,
                            message: msg.to_string(),
                        }
                    } else {
                        failure(&self.config, msg)
                    });
                }
                "result" => {
                    let usage = &value["usage"];
                    response.usage.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0);
                    response.usage.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
                    response.usage.cache_read_tokens =
                        usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    response.usage.cache_write_tokens =
                        usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                    if value["is_error"].as_bool() == Some(true) {
                        let msg = value["result"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("Claude CLI returned an error");
                        stream_error = Some(if looks_like_rate_limit(msg) {
                            MehError::RateLimited {
                                provider: self.config.id.clone(),
                                retry_after_secs: None,
                                message: msg.to_string(),
                            }
                        } else {
                            failure(&self.config, msg)
                        });
                    } else if let Some(text) = value["result"].as_str() {
                        final_result = Some(text.to_string());
                        if !streamed_since_tool && !text.is_empty() {
                            (ctx.on_text)(text);
                            streamed_any = true;
                        }
                    }
                    // Close stdin so bidirectional stream-json Claude exits immediately after result.
                    drop(stdin_pipe.take());
                }
                _ => {}
            }
        }

        drop(stdin_pipe.take());
        let status = child
            .wait()
            .map_err(|_| failure(&self.config, "failed to wait on Claude CLI"))?;
        let _ = reader_handle.join();
        let stderr_text = stderr_handle.join().unwrap_or_default();

        if let Some(err) = stream_error {
            return Err(err);
        }
        if let Some(text) = final_result {
            response.text = text;
            return Ok((response, captured_session_id, streamed_any));
        }
        if !status.success() {
            let snippet = trim_error_snippet(&stderr_text);
            if looks_like_rate_limit(&snippet) {
                return Err(MehError::RateLimited {
                    provider: self.config.id.clone(),
                    retry_after_secs: None,
                    message: snippet,
                });
            }
            let msg = if snippet.is_empty() {
                format!("Claude CLI exited with {status}")
            } else {
                format!("Claude CLI exited with {status}: {snippet}")
            };
            return Err(failure(&self.config, &msg));
        }
        Err(failure(&self.config, "Claude stream ended before result"))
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
        Ok(cli_models_with_defaults(&self.config))
    }
    fn set_effort(&self, effort: ReasoningEffort) {
        self.effort.store(effort.as_u8(), Ordering::Release);
    }
    fn reset_session(&self) {
        if let Ok(mut guard) = self.session_id.lock() {
            *guard = None;
        }
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: None,
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |_| {},
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        self.complete_native_turn(request, &mut ctx)
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> Result<CompletionResponse> {
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: Some(directory),
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |_| {},
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        self.complete_native_turn(request, &mut ctx)
    }
    fn complete_native_turn(
        &self,
        request: CompletionRequest,
        ctx: &mut NativeTurnContext<'_>,
    ) -> Result<CompletionResponse> {
        let existing = self.session_id();
        match self.run_claude_turn(&request, ctx, existing.as_deref()) {
            Ok((resp, sid, _)) => {
                if let Some(sid) = sid {
                    if let Ok(mut guard) = self.session_id.lock() {
                        *guard = Some(sid);
                    }
                }
                Ok(resp)
            }
            Err(MehError::Interrupted) => Err(MehError::Interrupted),
            Err(err) if existing.is_some() => {
                // If `--resume` failed (e.g. expired session), reset once and retry fresh
                // only when the error is not a rate limit.
                if matches!(err, MehError::RateLimited { .. }) {
                    return Err(err);
                }
                self.reset_session();
                let (resp, sid, _) = self.run_claude_turn(&request, ctx, None)?;
                if let Some(sid) = sid {
                    if let Ok(mut guard) = self.session_id.lock() {
                        *guard = Some(sid);
                    }
                }
                Ok(resp)
            }
            Err(err) => Err(err),
        }
    }
}

pub struct CodexCliAdapter {
    config: ProviderConfig,
    usage_client: crate::reset_credits::CodexUsageClient,
    codex_home: std::path::PathBuf,
    thread_id: Mutex<Option<String>>,
    effort: AtomicU8,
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
            thread_id: Mutex::new(None),
            effort: AtomicU8::new(ReasoningEffort::Auto.as_u8()),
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
    pub fn thread_id(&self) -> Option<String> {
        self.thread_id.lock().ok().and_then(|g| g.clone())
    }
    fn effective_effort(&self, override_effort: ReasoningEffort) -> ReasoningEffort {
        if override_effort != ReasoningEffort::Auto {
            override_effort
        } else {
            ReasoningEffort::from_u8(self.effort.load(Ordering::Acquire))
        }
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

    fn run_codex_turn(
        &self,
        request: &CompletionRequest,
        ctx: &mut NativeTurnContext<'_>,
        resume_id: Option<&str>,
    ) -> Result<(CompletionResponse, Option<String>)> {
        let effort = self.effective_effort(ctx.effort);
        let args = build_codex_args(
            &self.config,
            &request.model,
            ctx.policy,
            effort,
            ctx.cli_tool_mode,
            ctx.mcp_config_json,
            resume_id,
        );
        let prompt = match (&request.system_prompt, resume_id.is_none()) {
            (Some(system), true) if !system.trim().is_empty() => {
                format!("{system}\n\n{}", request.prompt)
            }
            _ => request.prompt.clone(),
        };
        let mut child = spawn_command(&self.config, "codex", &args, ctx.cwd, true)?;
        let pid = child.id();
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(prompt.as_bytes())
                .map_err(|_| failure(&self.config, "failed to write Codex prompt"))?;
        }
        let stderr_handle = spawn_stderr_collector(child.stderr.take());
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure(&self.config, "missing Codex stdout pipe"))?;
        let (line_tx, line_rx) = std::sync::mpsc::channel::<Option<String>>();
        let reader_handle = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if line_tx.send(Some(l)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = line_tx.send(None);
        });

        let mut response = generic_response(String::new());
        let mut captured_thread: Option<String> = None;
        let mut messages: Vec<String> = Vec::new();
        let mut turn_error: Option<String> = None;
        let mut saw_json_event = false;
        let mut raw_fallback = String::new();

        loop {
            if ctx.cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                kill_process_tree(pid);
                let _ = child.wait();
                let _ = reader_handle.join();
                let _ = stderr_handle.join();
                return Err(MehError::Interrupted);
            }
            let line = match line_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                // Codex sometimes logs non-JSON warning lines; keep as fallback only if no JSON arrives.
                if !saw_json_event {
                    if !raw_fallback.is_empty() {
                        raw_fallback.push('\n');
                    }
                    raw_fallback.push_str(&line);
                }
                continue;
            };
            saw_json_event = true;
            match value["type"].as_str().unwrap_or("") {
                "thread.started" => {
                    if let Some(tid) = value["thread_id"].as_str().filter(|s| !s.is_empty()) {
                        captured_thread = Some(tid.to_string());
                    }
                }
                "turn.started" => (ctx.on_status)("Thinking…"),
                "item.started" => {
                    let item = &value["item"];
                    match item["type"].as_str().unwrap_or("") {
                        "command_execution" => {
                            let cmd = item["command"].as_str().unwrap_or("");
                            (ctx.on_status)("Running tool: run_command");
                            (ctx.on_tool)(
                                "run_command",
                                &serde_json::json!({ "command": cmd }).to_string(),
                            );
                        }
                        "file_change" => {
                            (ctx.on_status)("Running tool: edit_file");
                            (ctx.on_tool)("edit_file", &item.to_string());
                        }
                        "mcp_tool_call" => {
                            let tool = item["tool"].as_str().unwrap_or("mcp_tool");
                            (ctx.on_status)(&format!("Running tool: {tool}"));
                            (ctx.on_tool)(tool, &item["arguments"].to_string());
                        }
                        "web_search" => {
                            let q = item["query"].as_str().unwrap_or("");
                            (ctx.on_status)("Running tool: web_search");
                            (ctx.on_tool)(
                                "web_search",
                                &serde_json::json!({ "query": q }).to_string(),
                            );
                        }
                        _ => {}
                    }
                }
                "item.completed" => {
                    let item = &value["item"];
                    if item["type"].as_str() == Some("agent_message") {
                        if let Some(text) = item["text"].as_str().filter(|t| !t.is_empty()) {
                            (ctx.on_status)("Responding…");
                            if !messages.is_empty() {
                                (ctx.on_text)("\n\n");
                            }
                            (ctx.on_text)(text);
                            messages.push(text.to_string());
                        }
                    }
                }
                "turn.completed" => {
                    let u = &value["usage"];
                    response.usage.input_tokens = u["input_tokens"].as_u64().unwrap_or(0);
                    response.usage.cache_read_tokens =
                        u["cached_input_tokens"].as_u64().unwrap_or(0);
                    response.usage.cache_write_tokens =
                        u["cache_write_input_tokens"].as_u64().unwrap_or(0);
                    response.usage.output_tokens = u["output_tokens"].as_u64().unwrap_or(0);
                    response.usage.reasoning_tokens =
                        u["reasoning_output_tokens"].as_u64().unwrap_or(0);
                }
                "turn.failed" | "error" => {
                    if let Some(msg) = value["error"]["message"]
                        .as_str()
                        .or_else(|| value["message"].as_str())
                    {
                        turn_error = Some(msg.to_string());
                    }
                }
                _ => {}
            }
        }

        let status = child
            .wait()
            .map_err(|_| failure(&self.config, "failed to wait on Codex CLI"))?;
        let _ = reader_handle.join();
        let stderr_text = stderr_handle.join().unwrap_or_default();

        if let Some(err_msg) = turn_error {
            if looks_like_rate_limit(&err_msg) {
                return Err(MehError::RateLimited {
                    provider: self.config.id.clone(),
                    retry_after_secs: None,
                    message: err_msg,
                });
            }
            return Err(failure(&self.config, &err_msg));
        }
        if !status.success() {
            let snippet = trim_error_snippet(&stderr_text);
            if looks_like_rate_limit(&snippet) {
                return Err(MehError::RateLimited {
                    provider: self.config.id.clone(),
                    retry_after_secs: None,
                    message: snippet,
                });
            }
            let msg = if snippet.is_empty() {
                format!("Codex CLI exited with {status}")
            } else {
                format!("Codex CLI exited with {status}: {snippet}")
            };
            return Err(failure(&self.config, &msg));
        }
        if !messages.is_empty() {
            response.text = messages.join("\n\n");
        } else if !saw_json_event && !raw_fallback.is_empty() {
            (ctx.on_text)(&raw_fallback);
            response.text = raw_fallback;
        }
        Ok((response, captured_thread))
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
        Ok(cli_models_with_defaults(&self.config))
    }
    fn set_effort(&self, effort: ReasoningEffort) {
        self.effort.store(effort.as_u8(), Ordering::Release);
    }
    fn reset_session(&self) {
        if let Ok(mut guard) = self.thread_id.lock() {
            *guard = None;
        }
    }
    fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: None,
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |_| {},
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        self.complete_native_turn(request, &mut ctx)
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> Result<CompletionResponse> {
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: Some(directory),
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |_| {},
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        self.complete_native_turn(request, &mut ctx)
    }
    fn complete_native_turn(
        &self,
        request: CompletionRequest,
        ctx: &mut NativeTurnContext<'_>,
    ) -> Result<CompletionResponse> {
        let existing = self.thread_id();
        match self.run_codex_turn(&request, ctx, existing.as_deref()) {
            Ok((resp, tid)) => {
                if let Some(tid) = tid {
                    if let Ok(mut guard) = self.thread_id.lock() {
                        *guard = Some(tid);
                    }
                }
                Ok(resp)
            }
            Err(MehError::Interrupted) => Err(MehError::Interrupted),
            Err(err) if existing.is_some() => {
                if matches!(err, MehError::RateLimited { .. }) {
                    return Err(err);
                }
                self.reset_session();
                let (resp, tid) = self.run_codex_turn(&request, ctx, None)?;
                if let Some(tid) = tid {
                    if let Ok(mut guard) = self.thread_id.lock() {
                        *guard = Some(tid);
                    }
                }
                Ok(resp)
            }
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_core::{AuthMethod, ProviderKind};

    fn test_cfg(id: &str, kind: ProviderKind, cmd: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            display_name: id.into(),
            kind,
            enabled: true,
            base_url: None,
            default_model: None,
            command: cmd.map(str::to_string),
            args: vec![],
            auth_method: AuthMethod::CliSession,
            reset_ticket_supported: false,
        }
    }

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

    #[test]
    fn claude_args_map_permissions_effort_resume_and_append_system_prompt() {
        let cfg = test_cfg("claude", ProviderKind::ClaudeCli, None);
        let req = CompletionRequest {
            model: "claude-opus-5-5".into(),
            system_prompt: Some("Project rules".into()),
            prompt: "hi".into(),
        };
        let full = PermissionPolicy {
            mode: PermissionMode::FullAccess,
            ..Default::default()
        };
        let args_full = build_claude_args(
            &cfg,
            &req,
            &full,
            ReasoningEffort::High,
            CliToolMode::Native,
            None,
            None,
            false,
        );
        assert!(args_full.contains(&"--tools".to_string()));
        assert!(args_full.contains(&"default".to_string()));
        assert!(!args_full.contains(&"--mcp-config".to_string()));
        assert!(args_full.contains(&"bypassPermissions".to_string()));
        assert!(args_full.contains(&"--dangerously-skip-permissions".to_string()));
        assert!(args_full.contains(&"--effort".to_string()));
        assert!(args_full.contains(&"high".to_string()));
        assert!(args_full.contains(&"--append-system-prompt".to_string()));
        assert!(!args_full.contains(&"--system-prompt".to_string()));

        let ask = PermissionPolicy::default();
        let args_resume = build_claude_args(
            &cfg,
            &req,
            &ask,
            ReasoningEffort::Max,
            CliToolMode::Native,
            None,
            Some("sess-123"),
            true,
        );
        assert!(args_resume.contains(&"--permission-prompt-tool".to_string()));
        assert!(args_resume.contains(&"stdio".to_string()));
        assert!(args_resume.contains(&"--resume".to_string()));
        assert!(args_resume.contains(&"sess-123".to_string()));
        assert!(args_resume.contains(&"max".to_string()));
        assert!(!args_resume.contains(&"--append-system-prompt".to_string()));

        // Hybrid passes both native tools and --mcp-config without --strict-mcp-config.
        let args_hybrid = build_claude_args(
            &cfg,
            &req,
            &full,
            ReasoningEffort::Auto,
            CliToolMode::Hybrid,
            Some("/tmp/mcp.json"),
            None,
            false,
        );
        assert!(args_hybrid.windows(2).any(|w| w == ["--tools", "default"]));
        assert!(args_hybrid
            .windows(2)
            .any(|w| w == ["--mcp-config", "/tmp/mcp.json"]));
        assert!(!args_hybrid.contains(&"--strict-mcp-config".to_string()));

        // MehOnly disables Claude built-in tools and enforces --strict-mcp-config.
        let args_meh_only = build_claude_args(
            &cfg,
            &req,
            &full,
            ReasoningEffort::Auto,
            CliToolMode::MehOnly,
            Some("/tmp/mcp.json"),
            None,
            false,
        );
        assert!(args_meh_only.windows(2).any(|w| w == ["--tools", ""]));
        assert!(args_meh_only.contains(&"--strict-mcp-config".to_string()));
        assert!(args_meh_only
            .windows(2)
            .any(|w| w == ["--mcp-config", "/tmp/mcp.json"]));
    }

    #[test]
    fn codex_args_map_permissions_effort_and_resume() {
        let cfg = test_cfg("codex", ProviderKind::CodexCli, None);
        let full = PermissionPolicy {
            mode: PermissionMode::FullAccess,
            ..Default::default()
        };
        let fresh = build_codex_args(
            &cfg,
            "gpt-6.2-sol",
            &full,
            ReasoningEffort::Max,
            CliToolMode::Native,
            None,
            None,
        );
        assert!(fresh.contains(&"--json".to_string()));
        assert!(fresh.contains(&"--skip-git-repo-check".to_string()));
        assert!(fresh.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(fresh.contains(&"model_reasoning_effort=\"xhigh\"".to_string()));

        let resumed = build_codex_args(
            &cfg,
            "gpt-6.2-sol",
            &PermissionPolicy::default(),
            ReasoningEffort::Low,
            CliToolMode::Native,
            None,
            Some("thread-99"),
        );
        assert_eq!(resumed[0], "exec");
        assert_eq!(resumed[1], "resume");
        assert!(resumed.contains(&"thread-99".to_string()));
        assert!(resumed.contains(&"sandbox_mode=\"read-only\"".to_string()));
        assert!(resumed.contains(&"model_reasoning_effort=\"low\"".to_string()));

        // Hybrid keeps FullAccess and injects MCP server command/args/url without leaking secrets.
        let mcp_json = serde_json::json!({
            "mcpServers": {
                "blender": {
                    "command": "uvx",
                    "args": ["blender-mcp"],
                    "env": { "SECRET_TOKEN": "super-secret" }
                },
                "remote_http": {
                    "type": "http",
                    "url": "http://127.0.0.1:8080/mcp",
                    "headers": { "Authorization": "Bearer top-secret" }
                },
                "bad.name": { "command": "nope" }
            }
        })
        .to_string();
        let hybrid = build_codex_args(
            &cfg,
            "gpt-6.2-sol",
            &full,
            ReasoningEffort::Auto,
            CliToolMode::Hybrid,
            Some(&mcp_json),
            None,
        );
        assert!(hybrid.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(hybrid.contains(&"mcp_servers.blender.command=\"uvx\"".to_string()));
        assert!(hybrid.contains(&"mcp_servers.blender.args=[\"blender-mcp\"]".to_string()));
        assert!(hybrid
            .contains(&"mcp_servers.remote_http.url=\"http://127.0.0.1:8080/mcp\"".to_string()));
        assert!(!hybrid.iter().any(|a| a.contains("super-secret")));
        assert!(!hybrid.iter().any(|a| a.contains("top-secret")));
        assert!(!hybrid.iter().any(|a| a.contains("bad.name")));

        // MehOnly forces read-only sandbox even when policy is FullAccess.
        let meh_only = build_codex_args(
            &cfg,
            "gpt-6.2-sol",
            &full,
            ReasoningEffort::Auto,
            CliToolMode::MehOnly,
            Some(&mcp_json),
            None,
        );
        assert!(!meh_only.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
        assert!(meh_only.windows(2).any(|w| w == ["--sandbox", "read-only"]));
        assert!(meh_only.contains(&"mcp_servers.blender.command=\"uvx\"".to_string()));
    }

    #[cfg(unix)]
    fn test_temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("meh-cli-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn claude_bidirectional_control_protocol_approves_streams_and_resumes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_temp_dir();
        let script = dir.join("fake-claude");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
resumed = "--resume" in args
if "--input-format" in args:
    msg = json.loads(sys.stdin.readline())
    prompt = msg["message"]["content"]
    print(json.dumps({"type": "system", "subtype": "init", "session_id": "sid-abc"}), flush=True)
    if not resumed:
        print(json.dumps({"type": "control_request", "request_id": "req-1", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "echo hi"}}}), flush=True)
        resp = json.loads(sys.stdin.readline())
        behavior = resp["response"]["response"]["behavior"]
        print(json.dumps({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": "echo hi"}}]}}), flush=True)
        print(json.dumps({"type": "stream_event", "event": {"delta": {"type": "text_delta", "text": f"turn1:{behavior}"}}}), flush=True)
        print(json.dumps({"type": "result", "session_id": "sid-abc", "is_error": False, "result": f"turn1:{behavior}", "usage": {"input_tokens": 10, "output_tokens": 5}}), flush=True)
    else:
        print(json.dumps({"type": "result", "session_id": "sid-abc", "is_error": False, "result": f"resumed:{prompt}", "usage": {"input_tokens": 4, "output_tokens": 2}}), flush=True)
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let adapter = ClaudeCliAdapter::new(test_cfg(
            "claude",
            ProviderKind::ClaudeCli,
            Some(&script.to_string_lossy()),
        ));
        let policy = PermissionPolicy::default();
        let mut streamed = String::new();
        let mut tools = Vec::new();
        let mut approved_tools = Vec::new();
        let mut ctx = NativeTurnContext {
            cwd: Some(&dir),
            policy: &policy,
            effort: ReasoningEffort::High,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |d| streamed.push_str(d),
            on_status: &mut |_| {},
            on_tool: &mut |name, _| tools.push(name.to_string()),
            approve: &mut |name, _| {
                approved_tools.push(name.to_string());
                true
            },
        };
        let r1 = adapter
            .complete_native_turn(
                CompletionRequest {
                    model: "claude-opus-5-5".into(),
                    system_prompt: None,
                    prompt: "first".into(),
                },
                &mut ctx,
            )
            .unwrap();
        assert_eq!(r1.text, "turn1:allow");
        assert_eq!(streamed, "turn1:allow");
        assert_eq!(approved_tools, vec!["Bash"]);
        assert_eq!(tools, vec!["Bash"]);
        assert_eq!(adapter.session_id().as_deref(), Some("sid-abc"));

        // Turn 2 automatically resumes `sid-abc`!
        let mut streamed2 = String::new();
        let mut ctx2 = NativeTurnContext {
            cwd: Some(&dir),
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |d| streamed2.push_str(d),
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| true,
        };
        let r2 = adapter
            .complete_native_turn(
                CompletionRequest {
                    model: "claude-opus-5-5".into(),
                    system_prompt: None,
                    prompt: "second".into(),
                },
                &mut ctx2,
            )
            .unwrap();
        assert_eq!(r2.text, "resumed:second");
        assert_eq!(streamed2, "resumed:second");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn codex_streams_jsonl_emits_tools_and_resumes_thread() {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_temp_dir();
        let script = dir.join("fake-codex");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
prompt = sys.stdin.read()
if "resume" not in args:
    print(json.dumps({"type": "thread.started", "thread_id": "thr-77"}), flush=True)
    print(json.dumps({"type": "item.started", "item": {"type": "command_execution", "command": "uname -a"}}), flush=True)
    print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": "hello1"}}), flush=True)
    print(json.dumps({"type": "turn.completed", "usage": {"input_tokens": 20, "cached_input_tokens": 5, "output_tokens": 3}}), flush=True)
else:
    print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": f"resumed:{prompt}"}}), flush=True)
    print(json.dumps({"type": "turn.completed", "usage": {"input_tokens": 10, "output_tokens": 2}}), flush=True)
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let adapter = CodexCliAdapter::new(test_cfg(
            "codex",
            ProviderKind::CodexCli,
            Some(&script.to_string_lossy()),
        ));
        let policy = PermissionPolicy::default();
        let mut streamed = String::new();
        let mut tools = Vec::new();
        let mut ctx = NativeTurnContext {
            cwd: Some(&dir),
            policy: &policy,
            effort: ReasoningEffort::Medium,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |d| streamed.push_str(d),
            on_status: &mut |_| {},
            on_tool: &mut |name, _| tools.push(name.to_string()),
            approve: &mut |_, _| false,
        };
        let r1 = adapter
            .complete_native_turn(
                CompletionRequest {
                    model: "gpt-6.2-sol".into(),
                    system_prompt: None,
                    prompt: "first".into(),
                },
                &mut ctx,
            )
            .unwrap();
        assert_eq!(r1.text, "hello1");
        assert_eq!(streamed, "hello1");
        assert_eq!(tools, vec!["run_command"]);
        assert_eq!(r1.usage.input_tokens, 20);
        assert_eq!(r1.usage.cache_read_tokens, 5);
        assert_eq!(adapter.thread_id().as_deref(), Some("thr-77"));

        let mut ctx2 = NativeTurnContext {
            cwd: Some(&dir),
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |_| {},
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        let r2 = adapter
            .complete_native_turn(
                CompletionRequest {
                    model: "gpt-6.2-sol".into(),
                    system_prompt: None,
                    prompt: "second".into(),
                },
                &mut ctx2,
            )
            .unwrap();
        assert_eq!(r2.text, "resumed:second");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
