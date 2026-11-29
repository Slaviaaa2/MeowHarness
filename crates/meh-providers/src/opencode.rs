//! Parsing and argument construction for the OpenCode CLI integration.
use meh_core::{PermissionPolicy, ReasoningEffort, TokenUsage};
use serde_json::Value;

/// Build a native turn's arguments without putting credentials on the command line.
pub fn build_opencode_args(
    model: &str,
    effort: ReasoningEffort,
    policy: &PermissionPolicy,
    session: Option<&str>,
    prompt: &str,
) -> Vec<String> {
    let model = if effort != ReasoningEffort::Auto && !model.contains('#') {
        format!("{model}#{}", effort.canonical_name())
    } else {
        model.to_owned()
    };
    let mut args = vec![
        "run".into(),
        "--format".into(),
        "json".into(),
        "--model".into(),
        model,
    ];
    if let Some(session) = session {
        args.extend(["--session".into(), session.into()]);
    }
    if matches!(effort, ReasoningEffort::High | ReasoningEffort::Max) {
        args.push("--thinking".into());
    }
    // `--auto` approves every OpenCode permission prompt, including unsandboxed shell
    // commands. meh's AutoApprove still asks before shell, so only pure FullAccess (no
    // per-tool overrides) may pass it.
    if crate::cli::is_pure_full_access(policy) {
        args.push("--auto".into());
    }
    // `--` keeps prompts that start with `-` from being parsed as flags.
    args.push("--".into());
    args.push(prompt.into());
    args
}

/// Parse provider/model identifiers from `opencode models` output.
pub fn parse_opencode_models(output: &str) -> Vec<meh_core::ModelInfo> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| {
            let Some((provider, model)) = line.split_once('/') else {
                return false;
            };
            !provider.is_empty() && !model.is_empty() && !line.chars().any(char::is_whitespace)
        })
        .map(meh_core::model_info)
        .collect()
}

/// A parsed event from the JSONL native turn stream.
#[derive(Debug, PartialEq)]
pub enum OpenCodeEvent {
    Session(String),
    Text(String),
    Reasoning(String),
    Tool { name: String, input: String },
    Usage(TokenUsage),
    Error(String),
    Ignore,
}

/// Parse an event. The session ID is available on every event separately via `opencode_session_id`.
pub fn parse_opencode_event(line: &str) -> OpenCodeEvent {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return OpenCodeEvent::Ignore;
    };
    let part = &value["part"];
    match value["type"].as_str().unwrap_or("") {
        "step_start" => value["sessionID"]
            .as_str()
            .map(|s| OpenCodeEvent::Session(s.into()))
            .unwrap_or(OpenCodeEvent::Ignore),
        "text" => OpenCodeEvent::Text(part["text"].as_str().unwrap_or("").into()),
        "reasoning" => OpenCodeEvent::Reasoning(part["text"].as_str().unwrap_or("").into()),
        "tool_use" => OpenCodeEvent::Tool {
            name: part["tool"].as_str().unwrap_or("tool").into(),
            input: part["state"]["input"].to_string(),
        },
        "step_finish" => {
            let t = &part["tokens"];
            OpenCodeEvent::Usage(TokenUsage {
                input_tokens: t["input"].as_u64().unwrap_or(0),
                output_tokens: t["output"].as_u64().unwrap_or(0),
                reasoning_tokens: t["reasoning"].as_u64().unwrap_or(0),
                cache_read_tokens: t["cache"]["read"].as_u64().unwrap_or(0),
                cache_write_tokens: t["cache"]["write"].as_u64().unwrap_or(0),
            })
        }
        "error" => OpenCodeEvent::Error(
            value["error"]["message"]
                .as_str()
                .unwrap_or("OpenCode error")
                .into(),
        ),
        _ => OpenCodeEvent::Ignore,
    }
}

/// Extract the session ID from any event.
pub fn opencode_session_id(line: &str) -> Option<String> {
    serde_json::from_str::<Value>(line)
        .ok()?
        .get("sessionID")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn args_map_effort_and_session() {
        let args = build_opencode_args(
            "p/m",
            ReasoningEffort::High,
            &PermissionPolicy::default(),
            Some("s"),
            "hi",
        );
        assert!(args.contains(&"p/m#high".into()));
        assert!(args.contains(&"--thinking".into()));
        assert!(args.windows(2).any(|v| v == ["--session", "s"]));
        assert!(!args.contains(&"--auto".into()));
    }
    #[test]
    fn events_and_models() {
        assert_eq!(
            parse_opencode_event(r#"{"type":"text","part":{"text":"hi"}}"#),
            OpenCodeEvent::Text("hi".into())
        );
        assert_eq!(parse_opencode_event("garbage"), OpenCodeEvent::Ignore);
        assert_eq!(parse_opencode_models("p/m\ninvalid\n\n").len(), 1);
    }
}

use crate::cli::{
    failure, kill_process_tree, looks_like_rate_limit, spawn_command, spawn_stderr_collector,
    trim_error_snippet,
};
use crate::{
    CompletionRequest, CompletionResponse, NativeTurnContext, ProviderAdapter, UsageTracker,
};
use meh_core::{MehError, ProviderConfig, ProviderKind, ProviderStatus, UsageSnapshot};
use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU8, Ordering},
        mpsc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub fn resolve_opencode_binary(
    command: Option<&str>,
    path: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> PathBuf {
    if let Some(command) = command {
        return PathBuf::from(command);
    }
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            let candidate = dir.join(if cfg!(windows) {
                "opencode.exe"
            } else {
                "opencode"
            });
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(home) = home {
        let candidate = home.join(".opencode/bin/opencode");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("opencode")
}

pub fn parse_opencode_stats(output: &str, provider: &str) -> meh_core::Result<UsageSnapshot> {
    let v: Value = serde_json::from_str(output).map_err(|_| MehError::ProviderUnavailable {
        provider: provider.into(),
        message: "invalid OpenCode stats JSON".into(),
    })?;
    let number = |key: &str| v[key].as_u64();
    let (Some(sessions), Some(prompts), Some(input), Some(output), Some(reasoning), Some(cost)) = (
        number("sessions"),
        number("prompts"),
        v["tokens"]["input"].as_u64(),
        v["tokens"]["output"].as_u64(),
        v["tokens"]["reasoning"].as_u64(),
        v["cost"].as_f64(),
    ) else {
        return Err(MehError::ProviderUnavailable {
            provider: provider.into(),
            message: "invalid OpenCode stats fields".into(),
        });
    };
    let compact = |n: u64| {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        } else if n >= 1000 {
            format!("{:.1}K", n as f64 / 1000.0)
        } else {
            n.to_string()
        }
    };
    let cached = v["tokens"]["cache"]["read"].as_u64().unwrap_or(0);
    let total = compact(input.saturating_add(output).saturating_add(reasoning));
    let note = format!(
        "OpenCode 7d: {sessions} sessions · {prompts} prompts · {total} tokens ({} cached) · ${cost:.2}",
        compact(cached)
    );
    Ok(UsageSnapshot {
        provider_id: provider.into(),
        captured_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
        windows: vec![],
        reset_tickets: vec![],
        source_note: Some(note),
    })
}

pub struct OpenCodeCliAdapter {
    config: ProviderConfig,
    binary: PathBuf,
    session: Mutex<Option<String>>,
    effort: AtomicU8,
}
impl OpenCodeCliAdapter {
    pub fn new(config: ProviderConfig) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let binary = resolve_opencode_binary(
            config.command.as_deref(),
            std::env::var_os("PATH").as_deref(),
            home.as_deref(),
        );
        Self {
            config,
            binary,
            session: Mutex::new(None),
            effort: AtomicU8::new(ReasoningEffort::Auto.as_u8()),
        }
    }
    fn spawn(&self, args: &[String], cwd: Option<&Path>) -> meh_core::Result<std::process::Child> {
        let mut config = self.config.clone();
        config.command = Some(self.binary.to_string_lossy().into_owned());
        spawn_command(&config, "opencode", args, cwd, false)
    }
    fn command(&self, args: &[&str]) -> meh_core::Result<String> {
        let mut child = self.spawn(
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            None,
        )?;
        let pid = child.id();
        let stderr = spawn_stderr_collector(child.stderr.take());
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure(&self.config, "missing OpenCode stdout"))?;
        let reader = thread::spawn(move || {
            let mut output = String::new();
            let _ = stdout.read_to_string(&mut output);
            output
        });
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| failure(&self.config, &e.to_string()))?
            {
                break status;
            }
            if start.elapsed() >= Duration::from_secs(10) {
                kill_process_tree(pid);
                let _ = child.wait();
                let _ = reader.join();
                let _ = stderr.join();
                return Err(failure(&self.config, "OpenCode command timed out"));
            }
            thread::sleep(Duration::from_millis(25));
        };
        let output = reader.join().unwrap_or_default();
        let error = stderr.join().unwrap_or_default();
        if !status.success() {
            return Err(failure(&self.config, &trim_error_snippet(&error)));
        }
        Ok(output)
    }
}
impl UsageTracker for OpenCodeCliAdapter {
    fn fetch_usage(&self) -> meh_core::Result<UsageSnapshot> {
        parse_opencode_stats(
            &self.command(&["stats", "--days", "7", "--json"])?,
            &self.config.id,
        )
    }
    fn use_reset_ticket(&self, _: &str) -> meh_core::Result<UsageSnapshot> {
        Err(failure(
            &self.config,
            "OpenCode does not support reset tickets",
        ))
    }
}
impl ProviderAdapter for OpenCodeCliAdapter {
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
    fn health_check(&self) -> meh_core::Result<ProviderStatus> {
        if !self.config.enabled {
            return Ok(ProviderStatus::Disabled);
        }
        Ok(match self.command(&["--version"]) {
            Ok(_) => ProviderStatus::Ready,
            Err(e) => ProviderStatus::Offline {
                reason: e.to_string(),
            },
        })
    }
    fn list_models(&self) -> meh_core::Result<Vec<meh_core::ModelInfo>> {
        let models = self
            .command(&["models"])
            .map(|s| parse_opencode_models(&s))
            .unwrap_or_default();
        Ok(if models.is_empty() {
            meh_core::default_models_for_kind(ProviderKind::OpenCodeCli)
        } else {
            models
        })
    }
    fn set_effort(&self, effort: ReasoningEffort) {
        self.effort.store(effort.as_u8(), Ordering::Release);
    }
    fn reset_session(&self) {
        if let Ok(mut s) = self.session.lock() {
            *s = None;
        }
    }
    fn supports_working_directory(&self) -> bool {
        true
    }
    fn complete(&self, request: CompletionRequest) -> meh_core::Result<CompletionResponse> {
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: None,
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: meh_core::CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |_| {},
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        self.complete_native_turn(request, &mut ctx)
    }
    fn complete_in_directory(
        &self,
        request: CompletionRequest,
        directory: &Path,
    ) -> meh_core::Result<CompletionResponse> {
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: Some(directory),
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: meh_core::CliToolMode::Native,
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
    ) -> meh_core::Result<CompletionResponse> {
        let session = self.session.lock().ok().and_then(|s| s.clone());
        let effort = if ctx.effort == ReasoningEffort::Auto {
            ReasoningEffort::from_u8(self.effort.load(Ordering::Acquire))
        } else {
            ctx.effort
        };
        let prompt = match (request.system_prompt.as_deref(), session.is_none()) {
            (Some(s), true) if !s.trim().is_empty() => format!("{s}\n\n{}", request.prompt),
            _ => request.prompt.clone(),
        };
        let args = build_opencode_args(
            &request.model,
            effort,
            ctx.policy,
            session.as_deref(),
            &prompt,
        );
        let mut child = self.spawn(&args, ctx.cwd)?;
        let pid = child.id();
        let stderr = spawn_stderr_collector(child.stderr.take());
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure(&self.config, "missing OpenCode stdout"))?;
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut response = CompletionResponse {
            text: String::new(),
            usage: TokenUsage::default(),
            tool_calls: vec![],
            provider_items: vec![],
        };
        let mut error = None;
        loop {
            if ctx.cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                kill_process_tree(pid);
                let _ = child.wait();
                drop(rx);
                let _ = reader.join();
                let _ = stderr.join();
                return Err(MehError::Interrupted);
            }
            let line = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(l) => l,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            };
            if let Some(id) = opencode_session_id(&line) {
                if let Ok(mut session) = self.session.lock() {
                    *session = Some(id);
                }
            }
            match parse_opencode_event(&line) {
                OpenCodeEvent::Text(text) => {
                    (ctx.on_text)(&text);
                    response.text.push_str(&text);
                }
                OpenCodeEvent::Tool { name, input } => {
                    (ctx.on_status)(&format!("Running tool: {name}"));
                    (ctx.on_tool)(&name, &input);
                }
                OpenCodeEvent::Usage(u) => {
                    response.usage.input_tokens += u.input_tokens;
                    response.usage.output_tokens += u.output_tokens;
                    response.usage.reasoning_tokens += u.reasoning_tokens;
                    response.usage.cache_read_tokens += u.cache_read_tokens;
                    response.usage.cache_write_tokens += u.cache_write_tokens;
                }
                OpenCodeEvent::Error(e) => error = Some(e),
                _ => {}
            }
        }
        let status = child
            .wait()
            .map_err(|e| failure(&self.config, &e.to_string()))?;
        let _ = reader.join();
        let stderr = stderr.join().unwrap_or_default();
        let message = error.or_else(|| {
            (!status.success()).then(|| {
                let s = trim_error_snippet(&stderr);
                if s.is_empty() {
                    format!("OpenCode exited with {status}")
                } else {
                    s
                }
            })
        });
        if let Some(message) = message {
            return Err(if looks_like_rate_limit(&message) {
                MehError::RateLimited {
                    provider: self.config.id.clone(),
                    retry_after_secs: None,
                    message,
                }
            } else {
                failure(&self.config, &message)
            });
        }
        Ok(response)
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    #[test]
    fn arguments_effort_permissions_and_variants() {
        let mut p = PermissionPolicy::default();
        for (effort, suffix) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::Medium, "medium"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::Max, "max"),
        ] {
            let a = build_opencode_args("p/m", effort, &p, Some("ses"), "hello");
            assert!(a.contains(&format!("p/m#{suffix}")));
            assert_eq!(
                a.contains(&"--thinking".into()),
                matches!(effort, ReasoningEffort::High | ReasoningEffort::Max)
            );
            assert!(a.windows(2).any(|w| w == ["--session", "ses"]));
            assert_eq!(&a[a.len() - 2..], ["--", "hello"]);
        }
        let dash = build_opencode_args("p/m", ReasoningEffort::Auto, &p, None, "-v please");
        assert_eq!(dash.last().map(String::as_str), Some("-v please"));
        assert_eq!(dash[dash.len() - 2], "--");
        // AutoApprove still asks before shell in meh, so it must not auto-approve OpenCode.
        p.mode = meh_core::PermissionMode::AutoApprove;
        let a = build_opencode_args("p/m#custom", ReasoningEffort::High, &p, None, "hello");
        assert!(a.contains(&"p/m#custom".into()));
        assert!(!a.contains(&"--auto".into()));
        p.mode = meh_core::PermissionMode::FullAccess;
        assert!(
            build_opencode_args("p/m", ReasoningEffort::Auto, &p, None, "hi")
                .contains(&"--auto".into())
        );
        p.tool_overrides
            .insert("shell".into(), meh_core::ToolPermissionOverride::Deny);
        assert!(
            !build_opencode_args("p/m", ReasoningEffort::Auto, &p, None, "hi")
                .contains(&"--auto".into())
        );
    }
    #[test]
    fn stats_and_events() {
        let s = parse_opencode_stats(r#"{"sessions":5,"prompts":7,"tokens":{"input":349671,"output":50507,"reasoning":91011,"cache":{"read":8749568}},"cost":0}"#, "p").unwrap();
        assert!(s
            .source_note
            .unwrap()
            .contains("491.2K tokens (8.7M cached)"));
        assert!(parse_opencode_stats("junk", "p").is_err());
        assert!(matches!(
            parse_opencode_event(
                r#"{"type":"tool_use","part":{"tool":"shell","state":{"input":{"command":"echo hi"}}}}"#
            ),
            OpenCodeEvent::Tool { .. }
        ));
        assert!(
            matches!(parse_opencode_event(r#"{"type":"step_finish","part":{"tokens":{"input":4}}}"#), OpenCodeEvent::Usage(u) if u.input_tokens == 4)
        );
        assert!(
            matches!(parse_opencode_event(r#"{"type":"error","error":{"message":"rate limit"}}"#), OpenCodeEvent::Error(e) if looks_like_rate_limit(&e))
        );
    }
    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "meh-opencode-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    #[test]
    fn binary_resolution_priority() {
        let dir = temp_dir();
        let path_dir = dir.as_path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        let path_bin = path_dir.join("opencode");
        std::fs::write(&path_bin, "").unwrap();
        let home_bin = dir.as_path().join(".opencode/bin/opencode");
        std::fs::create_dir_all(home_bin.parent().unwrap()).unwrap();
        std::fs::write(&home_bin, "").unwrap();
        assert_eq!(
            resolve_opencode_binary(
                Some("custom"),
                Some(path_dir.as_os_str()),
                Some(dir.as_path())
            ),
            PathBuf::from("custom")
        );
        assert_eq!(
            resolve_opencode_binary(None, Some(path_dir.as_os_str()), Some(dir.as_path())),
            path_bin
        );
        assert_eq!(
            resolve_opencode_binary(None, None, Some(dir.as_path())),
            home_bin
        );
        assert_eq!(
            resolve_opencode_binary(None, None, None),
            PathBuf::from("opencode")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn mock_session_resume_and_usage() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let script = dir.as_path().join("opencode");
        let log = dir.as_path().join("args");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nprintf '%s\\n' '{{\"type\":\"text\",\"sessionID\":\"ses_test\",\"part\":{{\"text\":\"hi\"}}}}' '{{\"type\":\"step_finish\",\"part\":{{\"tokens\":{{\"input\":2}}}}}}' '{{\"type\":\"step_finish\",\"part\":{{\"tokens\":{{\"input\":3}}}}}}'\n", log.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = ProviderConfig {
            id: "test".into(),
            display_name: "test".into(),
            kind: ProviderKind::OpenCodeCli,
            enabled: true,
            base_url: None,
            default_model: None,
            command: Some(script.to_string_lossy().into_owned()),
            args: vec![],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        };
        let adapter = OpenCodeCliAdapter::new(config);
        let request = CompletionRequest {
            model: "p/m".into(),
            system_prompt: None,
            prompt: "hello".into(),
        };
        let mut text = String::new();
        let policy = PermissionPolicy::default();
        let mut ctx = NativeTurnContext {
            cwd: Some(dir.as_path()),
            policy: &policy,
            effort: ReasoningEffort::Auto,
            cli_tool_mode: meh_core::CliToolMode::Native,
            mcp_config_json: None,
            cancel: None,
            on_text: &mut |s| text.push_str(s),
            on_status: &mut |_| {},
            on_tool: &mut |_, _| {},
            approve: &mut |_, _| false,
        };
        let result = adapter
            .complete_native_turn(request.clone(), &mut ctx)
            .unwrap();
        assert_eq!(result.usage.input_tokens, 5);
        adapter.complete_native_turn(request, &mut ctx).unwrap();
        assert_eq!(text, "hihi");
        assert!(std::fs::read_to_string(log)
            .unwrap()
            .contains("--session\nses_test\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
