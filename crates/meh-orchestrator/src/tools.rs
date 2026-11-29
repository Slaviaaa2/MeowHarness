//! Permission-gated filesystem and shell operations with undo checkpoints.
pub use crate::{PermissionDecision, PermissionMode, PermissionPolicy, ToolAccess};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

pub fn permission(mode: PermissionMode, access: ToolAccess) -> PermissionDecision {
    mode.base_decision(access)
}

struct Checkpoint {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}
/// Undo only restores a file if it still contains the bytes written by this engine.
pub struct ToolEngine {
    root: PathBuf,
    shell_manager: std::sync::Arc<crate::shell_manager::ShellManager>,
    subagent_spawner: Option<std::sync::Arc<dyn crate::subagents::SubagentSpawner>>,
    additional_roots: Vec<PathBuf>,
    policy: PermissionPolicy,
    checkpoints: Vec<Checkpoint>,
    remotes: Vec<meh_core::RemoteHostConfig>,
    secrets: crate::secrets::SecretVault,
    web_search: meh_config::WebSearchConfig,
    web_search_store: Option<std::sync::Arc<dyn meh_config::credentials::CredentialStore>>,
    web_search_endpoints: Option<crate::web_search::WebSearchEndpoints>,
    ui_style_sink: Option<std::sync::Arc<dyn crate::ui_style::UiStyleSink>>,
    /// Tests ignore real environment variables so a developer's keys/URLs never leak in.
    #[cfg(test)]
    pub(crate) web_search_ignore_env: bool,
}

/// Upper bound on `web_search` tool output returned to the model.
const WEB_SEARCH_OUTPUT_LIMIT: usize = 32 * 1024;

impl ToolEngine {
    pub fn set_shell_manager(&mut self, mgr: std::sync::Arc<crate::shell_manager::ShellManager>) {
        self.shell_manager = mgr;
    }
    pub fn shell_manager(&self) -> &std::sync::Arc<crate::shell_manager::ShellManager> {
        &self.shell_manager
    }
    pub fn set_subagent_spawner(
        &mut self,
        spawner: std::sync::Arc<dyn crate::subagents::SubagentSpawner>,
    ) {
        self.subagent_spawner = Some(spawner);
    }
    pub fn subagent_spawner(
        &self,
    ) -> Option<&std::sync::Arc<dyn crate::subagents::SubagentSpawner>> {
        self.subagent_spawner.as_ref()
    }

    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.policy.mode = mode;
    }
    pub fn set_policy(&mut self, policy: PermissionPolicy) {
        self.policy = policy;
    }
    pub fn policy(&self) -> &PermissionPolicy {
        &self.policy
    }
    pub fn secrets(&self) -> &crate::secrets::SecretVault {
        &self.secrets
    }
    pub fn secrets_mut(&mut self) -> &mut crate::secrets::SecretVault {
        &mut self.secrets
    }
    /// Replace the `[web_search]` settings used by the `web_search` tool (live config sync).
    pub fn set_web_search_config(&mut self, config: meh_config::WebSearchConfig) {
        self.web_search = config;
    }
    pub fn web_search_config(&self) -> &meh_config::WebSearchConfig {
        &self.web_search
    }
    /// Credential store holding `web_search:<provider>` API keys.
    pub fn set_web_search_credentials(
        &mut self,
        store: std::sync::Arc<dyn meh_config::credentials::CredentialStore>,
    ) {
        self.web_search_store = Some(store);
    }
    /// Override backend endpoints (tests and self-hosted proxies).
    pub fn set_web_search_endpoints(&mut self, endpoints: crate::web_search::WebSearchEndpoints) {
        self.web_search_endpoints = Some(endpoints);
    }
    /// Install the host sink behind `update_ui_style`; without one the tool reports itself unavailable.
    pub fn set_ui_style_sink(&mut self, sink: std::sync::Arc<dyn crate::ui_style::UiStyleSink>) {
        self.ui_style_sink = Some(sink);
    }
    /// Permission-gated live theme update: patch the sink's current theme and persist the result.
    fn update_ui_style(&self, args: &serde_json::Value, approved: bool) -> io::Result<String> {
        self.authorize_tool("update_ui_style", approved)?;
        let sink = self.ui_style_sink.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "UI style changes are unavailable in this session",
            )
        })?;
        let (theme, changes) = crate::ui_style::apply_ui_style_patch(&sink.current(), args)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let preset = theme.preset.label();
        sink.apply(theme)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let summary = if changes.is_empty() {
            "no changes (values already set)".to_string()
        } else {
            changes.join(", ")
        };
        Ok(format!("Updated UI style: {summary}. Preset: {preset}."))
    }
    /// Permission-gated web search returning redacted, size-capped text for the model.
    pub fn web_search(
        &self,
        request: &crate::web_search::WebSearchRequest,
        approved: bool,
    ) -> io::Result<String> {
        #[cfg(test)]
        if self.web_search_ignore_env {
            return self.web_search_with_env(request, approved, &|_| None);
        }
        self.web_search_with_env(request, approved, &|k| std::env::var(k).ok())
    }
    fn web_search_with_env(
        &self,
        request: &crate::web_search::WebSearchRequest,
        approved: bool,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> io::Result<String> {
        use crate::web_search::{redact_keys, WebSearchClient, WebSearchKeys};
        self.authorize_tool("web_search", approved)?;
        let keys = WebSearchKeys::resolve_with(self.web_search_store.as_deref(), env);
        let mut client = WebSearchClient::new_with_env(self.web_search.clone(), keys.clone(), env);
        if let Some(endpoints) = &self.web_search_endpoints {
            client = client.with_endpoints(endpoints.clone());
        }
        let scrub = |text: &str| self.secrets.redact_output(&redact_keys(text, &keys));
        match client.search(request) {
            Ok(response) => Ok(cap_output(
                scrub(&response.to_text()),
                WEB_SEARCH_OUTPUT_LIMIT,
            )),
            Err(error) => Err(io::Error::other(scrub(&error.message))),
        }
    }
    pub fn new(root: impl AsRef<Path>, mode: PermissionMode) -> io::Result<Self> {
        Self::with_additional_roots(root, &[], mode)
    }
    /// Relative paths remain anchored at `root`; additional roots must be absolute existing directories.
    pub fn with_additional_roots(
        root: impl AsRef<Path>,
        additional: &[PathBuf],
        mode: PermissionMode,
    ) -> io::Result<Self> {
        Self::with_policy(root, additional, PermissionPolicy::from_mode(mode))
    }
    pub fn with_policy(
        root: impl AsRef<Path>,
        additional: &[PathBuf],
        policy: PermissionPolicy,
    ) -> io::Result<Self> {
        let root = root.as_ref().canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace root is not a directory",
            ));
        }
        let mut additional_roots = Vec::new();
        for path in additional {
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "additional workspace root must be absolute",
                ));
            }
            let path = path.canonicalize()?;
            if !path.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "additional workspace root is not a directory",
                ));
            }
            if path != root && !additional_roots.contains(&path) {
                additional_roots.push(path);
            }
        }
        Ok(Self {
            root,
            shell_manager: std::sync::Arc::new(crate::shell_manager::ShellManager::new()),
            subagent_spawner: None,
            additional_roots,
            policy,
            checkpoints: Vec::new(),
            remotes: Vec::new(),
            secrets: crate::secrets::SecretVault::default(),
            web_search: meh_config::WebSearchConfig::default(),
            web_search_store: None,
            web_search_endpoints: None,
            ui_style_sink: None,
            #[cfg(test)]
            web_search_ignore_env: true,
        })
    }
    fn contains_resolved(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
            || self
                .additional_roots
                .iter()
                .any(|root| path.starts_with(root))
    }
    /// External tools are treated as potentially state-changing regardless of server hints.
    pub fn external_decision(&self) -> PermissionDecision {
        self.policy.external_decision()
    }
    pub fn decision_for(&self, name: &str) -> Option<PermissionDecision> {
        self.policy.decision_for_tool(name)
    }
    pub fn set_remotes(&mut self, remotes: Vec<meh_core::RemoteHostConfig>) {
        self.remotes = remotes;
    }
    pub fn remotes(&self) -> &[meh_core::RemoteHostConfig] {
        &self.remotes
    }
    pub fn remote(&self, id: &str) -> Option<&meh_core::RemoteHostConfig> {
        self.remotes.iter().find(|r| r.id == id)
    }
    pub fn effective_decision(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Option<PermissionDecision> {
        if name != "remote_exec" {
            return self.decision_for(name);
        }
        let global = self.decision_for(name).unwrap_or(PermissionDecision::Deny);
        let remote = args
            .get("remote_id")
            .and_then(|v| v.as_str())
            .and_then(|id| self.remote(id))
            .filter(|r| r.enabled);
        Some(match remote {
            None => PermissionDecision::Deny,
            Some(_) if global == PermissionDecision::Deny => PermissionDecision::Deny,
            Some(r) if r.access_mode != meh_core::RemoteAccessMode::Allow => {
                PermissionDecision::Ask
            }
            Some(_) => global,
        })
    }
    fn authorize_tool(&self, tool: &str, approved: bool) -> io::Result<()> {
        match self.policy.decision_for_tool(tool) {
            Some(PermissionDecision::Allow) => Ok(()),
            Some(PermissionDecision::Ask) if approved => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "tool operation not permitted",
            )),
        }
    }
    fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        // Resolve the nearest existing ancestor to catch symlinks even for new files.
        let mut ancestor = candidate.as_path();
        while fs::symlink_metadata(ancestor).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            ancestor = ancestor
                .parent()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid path"))?;
        }
        let resolved = ancestor.canonicalize()?;
        if !self.contains_resolved(&resolved)
            || candidate
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "path outside workspace",
            ));
        }
        Ok(candidate)
    }
    fn read_file_inner(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(self.resolve(path)?)
    }
    fn write_file_inner(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        let path = self.resolve(path)?;
        let before = match fs::read(&path) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        fs::write(&path, data)?;
        self.checkpoints.push(Checkpoint {
            path,
            before,
            after: data.to_vec(),
        });
        Ok(())
    }
    pub fn read_file(&self, path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
        self.read_file_with_approval(path, false)
    }
    pub fn read_file_with_approval(
        &self,
        path: impl AsRef<Path>,
        approved: bool,
    ) -> io::Result<Vec<u8>> {
        self.authorize_tool("read_file", approved)?;
        self.read_file_inner(path.as_ref())
    }
    pub fn write_file(
        &mut self,
        path: impl AsRef<Path>,
        data: &[u8],
        approved: bool,
    ) -> io::Result<()> {
        self.authorize_tool("write_file", approved)?;
        self.write_file_inner(path.as_ref(), data)
    }
    pub fn edit_file(
        &mut self,
        path: impl AsRef<Path>,
        old: &str,
        new: &str,
        approved: bool,
    ) -> io::Result<()> {
        self.authorize_tool("edit_file", approved)?;
        let text = String::from_utf8(self.read_file_inner(path.as_ref())?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if old.is_empty() || text.matches(old).count() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "edit must match exactly once",
            ));
        }
        self.write_file_inner(path.as_ref(), text.replacen(old, new, 1).as_bytes())
    }
    pub fn undo(&mut self, approved: bool) -> io::Result<()> {
        self.authorize_tool("write_file", approved)?;
        let checkpoint = self
            .checkpoints
            .last()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no checkpoint"))?;
        let path = self.resolve(&checkpoint.path)?;
        if fs::read(&path)? != checkpoint.after {
            return Err(io::Error::other("file changed since checkpoint"));
        }
        match &checkpoint.before {
            Some(bytes) => fs::write(&path, bytes)?,
            None => fs::remove_file(&path)?,
        }
        self.checkpoints.pop();
        Ok(())
    }
    /// Returns the last checkpoint as a readable before/after diff.
    pub fn diff(&self) -> Option<String> {
        let checkpoint = self.checkpoints.last()?;
        let before = checkpoint.before.as_deref().unwrap_or_default();
        let before = String::from_utf8_lossy(before);
        let after = String::from_utf8_lossy(&checkpoint.after);
        let mut out = format!(
            "--- {}\n+++ {}\n",
            checkpoint.path.display(),
            checkpoint.path.display()
        );
        for line in before.lines() {
            out.push_str(&format!("-{line}\n"));
        }
        for line in after.lines() {
            out.push_str(&format!("+{line}\n"));
        }
        Some(out)
    }
    /// Expand a workspace-relative glob, excluding paths that resolve outside the workspace.
    pub fn glob(&self, pattern: &str) -> io::Result<Vec<PathBuf>> {
        self.glob_with_approval(pattern, false)
    }
    pub fn glob_with_approval(&self, pattern: &str, approved: bool) -> io::Result<Vec<PathBuf>> {
        self.authorize_tool("glob", approved)?;
        let pattern_path = Path::new(pattern);
        if pattern_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pattern outside workspace",
            ));
        }
        let full_pattern = if pattern_path.is_absolute() {
            let root = std::iter::once(&self.root)
                .chain(&self.additional_roots)
                .filter(|root| pattern_path.starts_with(root))
                .max_by_key(|root| root.components().count())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::PermissionDenied, "pattern outside workspace")
                })?;
            let suffix = pattern_path.strip_prefix(root).map_err(io::Error::other)?;
            format!(
                "{}/{}",
                glob::Pattern::escape(&root.to_string_lossy()),
                suffix.to_string_lossy()
            )
        } else {
            format!(
                "{}/{}",
                glob::Pattern::escape(&self.root.to_string_lossy()),
                pattern
            )
        };
        let mut results = Vec::new();
        for path in
            glob::glob(&full_pattern).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
        {
            let path = path.map_err(io::Error::other)?;
            if self.contains_resolved(&path.canonicalize()?) {
                results.push(path);
            }
        }
        results.sort();
        Ok(results)
    }
    /// Search regular files under a directory without following symlinked directories.
    pub fn grep(
        &self,
        directory: impl AsRef<Path>,
        needle: &str,
    ) -> io::Result<Vec<(PathBuf, usize, String)>> {
        self.grep_with_approval(directory, needle, false)
    }
    pub fn grep_with_approval(
        &self,
        directory: impl AsRef<Path>,
        needle: &str,
        approved: bool,
    ) -> io::Result<Vec<(PathBuf, usize, String)>> {
        self.authorize_tool("grep", approved)?;
        let mut pending = vec![self.resolve(directory.as_ref())?];
        let mut matches = Vec::new();
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if kind.is_file() {
                    let content = match fs::read_to_string(entry.path()) {
                        Ok(text) => text,
                        Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
                        Err(e) => return Err(e),
                    };
                    for (index, line) in content.lines().enumerate() {
                        if line.contains(needle) {
                            matches.push((entry.path(), index + 1, line.to_owned()));
                        }
                    }
                }
            }
        }
        matches.sort();
        Ok(matches)
    }
    pub fn shell(&self, command: &str, approved: bool) -> io::Result<std::process::Output> {
        self.authorize_tool("shell", approved)?;
        let mut process = shell_command(command, &self.root);
        let prepared = self.secrets.prepare_shell_env()?;
        prepared.apply(&mut process);
        process.output()
    }
    /// Execute a shell command with injected secrets, redact any leaked secret values from
    /// stdout/stderr, and immediately expire `SecretScope::Once` entries.
    pub fn shell_redacted(
        &mut self,
        command: &str,
        approved: bool,
    ) -> io::Result<(std::process::ExitStatus, String, String)> {
        self.authorize_tool("shell", approved)?;
        let mut process = shell_command(command, &self.root);
        let prepared = self.secrets.prepare_shell_env()?;
        prepared.apply(&mut process);
        let output = process.output()?;
        let stdout = self
            .secrets
            .redact_output(&String::from_utf8_lossy(&output.stdout));
        let stderr = self
            .secrets
            .redact_output(&String::from_utf8_lossy(&output.stderr));
        prepared.consume_once(&mut self.secrets);
        Ok((output.status, stdout, stderr))
    }
}

/// Truncate `text` to at most `limit` bytes on a char boundary, marking the cut.
fn cap_output(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("\n…[truncated]");
    text
}

fn shell_command(command: &str, root: &Path) -> Command {
    #[cfg(unix)]
    let mut process = {
        let mut p = Command::new("sh");
        p.arg("-c");
        p
    };
    #[cfg(windows)]
    let mut process = {
        let mut p = Command::new("cmd");
        p.arg("/C");
        p
    };
    process.arg(command).current_dir(root);
    process
}

impl ToolEngine {
    /// Dispatch a tool call after the host has resolved any interactive approval.
    pub fn execute(
        &mut self,
        name: &str,
        args: &serde_json::Value,
        approved: bool,
    ) -> io::Result<String> {
        let arg = |name: &str| {
            args.get(name)
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("missing string argument: {name}"),
                    )
                })
        };
        match name {
            "remote_list" => {
                self.authorize_tool(name, approved)?;
                let entries: Vec<_> = self.remotes.iter().filter(|r| r.enabled).map(|r| serde_json::json!({"id":r.id,"target":r.display_target(),"access_mode":r.access_mode.cli_name(),"working_dir":r.working_dir,"description":r.description,"strict_host_key_checking":r.strict_host_key_checking,"identity_file_configured":r.identity_file.is_some()})).collect();
                Ok(self
                    .secrets
                    .redact_output(&serde_json::to_string(&entries).map_err(io::Error::other)?))
            }
            "remote_exec" => {
                match self.effective_decision(name, args) {
                    Some(PermissionDecision::Allow) => (),
                    Some(PermissionDecision::Ask) if approved => (),
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "tool operation not permitted",
                        ))
                    }
                }
                let remote = self
                    .remote(arg("remote_id")?)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "remote not found"))?;
                let output = crate::remote::execute_remote_command(
                    remote,
                    arg("command")?,
                    &self.secrets,
                    args.get("timeout_secs")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                )?;
                let exit = if output.timed_out {
                    "timeout".to_string()
                } else {
                    output
                        .exit_code
                        .map_or_else(|| "signal".to_string(), |v| v.to_string())
                };
                Ok(format!(
                    "remote: {} ({})\nexit: {}\nstdout:\n{}\nstderr:\n{}{}",
                    remote.id,
                    remote.display_target(),
                    exit,
                    output.stdout,
                    output.stderr,
                    if output.truncated {
                        "\n[output truncated at 64 KiB]"
                    } else {
                        ""
                    }
                ))
            }
            "read_file" => String::from_utf8(self.read_file_with_approval(arg("path")?, approved)?)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            "write_file" => {
                self.write_file(arg("path")?, arg("content")?.as_bytes(), approved)?;
                Ok("File written".into())
            }
            "edit_file" => {
                self.edit_file(arg("path")?, arg("old")?, arg("new")?, approved)?;
                Ok("File edited".into())
            }
            "glob" => serde_json::to_string(&self.glob_with_approval(arg("pattern")?, approved)?)
                .map_err(io::Error::other),
            "grep" => serde_json::to_string(&self.grep_with_approval(
                arg("directory")?,
                arg("needle")?,
                approved,
            )?)
            .map_err(io::Error::other),
            "shell" => {
                if args
                    .get("background")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    self.authorize_tool("shell", approved)?;
                    let env = self.secrets.prepare_shell_env()?;
                    let info = self
                        .shell_manager
                        .spawn(arg("command")?, &self.root, &self.secrets)
                        .map_err(io::Error::other)?;
                    env.expire_once(&mut self.secrets);
                    return Ok(serde_json::json!({"id":info.id,"pid":info.pid,"status":info.status,"command":info.command}).to_string());
                }
                let (status, stdout, stderr) = self.shell_redacted(arg("command")?, approved)?;
                Ok(format!(
                    "exit: {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                ))
            }
            "manage_shell" => {
                let action = arg("action")?;
                let decision = self
                    .decision_for("manage_shell")
                    .unwrap_or(PermissionDecision::Deny);
                if decision == PermissionDecision::Deny
                    || (decision == PermissionDecision::Ask
                        && matches!(action, "send_input" | "kill")
                        && !approved)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "tool operation not permitted",
                    ));
                }
                let value = match action {
                    "list" => serde_json::to_value(self.shell_manager.list()),
                    "status" => serde_json::to_value(
                        self.shell_manager
                            .get(arg("id")?)
                            .ok_or_else(|| io::Error::other("unknown shell"))?,
                    ),
                    "send_input" => serde_json::to_value(
                        self.shell_manager
                            .send_input(arg("id")?, arg("input")?)
                            .map_err(io::Error::other)?,
                    ),
                    "kill" => serde_json::to_value(
                        self.shell_manager
                            .kill(arg("id")?)
                            .map_err(io::Error::other)?,
                    ),
                    _ => return Err(io::Error::other("unknown shell action")),
                }
                .map_err(io::Error::other)?;
                Ok(self.secrets.redact_output(&value.to_string()))
            }
            "spawn_subagent" => {
                self.authorize_tool("spawn_subagent", approved)?;
                let spawner = self
                    .subagent_spawner
                    .as_ref()
                    .ok_or_else(|| io::Error::other("subagent spawner unavailable"))?;
                let request = crate::SubagentRequest {
                    role: args
                        .get("role")
                        .and_then(|v| v.as_str())
                        .unwrap_or("worker")
                        .into(),
                    provider_id: args
                        .get("provider_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .into(),
                    model_id: args
                        .get("model_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    prompt: arg("prompt")?.into(),
                    isolated_worktree: args
                        .get("isolated_worktree")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                };
                let info = spawner.spawn(request).map_err(io::Error::other)?;
                Ok(self.secrets.redact_output(&serde_json::json!({"id":info.id,"role":info.role,"provider_id":info.provider_id,"model_id":info.model_id,"status":info.status}).to_string()))
            }
            "web_search" => {
                let request = crate::web_search::WebSearchRequest::from_tool_args(args)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                self.web_search(&request, approved)
            }
            "update_ui_style" => self.update_ui_style(args, approved),
            _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown tool")),
        }
    }
}

/// Tool schemas exposed to providers that support structured tool calls.
pub fn definitions() -> Vec<meh_providers::ToolDefinition> {
    use serde_json::json;
    let specs: &[(&str, &str, &[&str])] = &[
        ("read_file", "Read a workspace file", &["path"]),
        ("write_file", "Write a workspace file", &["path", "content"]),
        (
            "edit_file",
            "Replace one exact occurrence",
            &["path", "old", "new"],
        ),
        ("glob", "Find files using a glob pattern", &["pattern"]),
        ("grep", "Search file contents", &["directory", "needle"]),
        ("shell", "Run a shell command", &["command"]),
    ];
    let mut defs: Vec<meh_providers::ToolDefinition> = specs.iter().map(|(name, description, fields)| {
        let properties = fields.iter().map(|field| ((*field).to_owned(), json!({"type": "string"}))).collect::<serde_json::Map<_, _>>();
        meh_providers::ToolDefinition { name: (*name).into(), description: (*description).into(), input_schema: json!({"type": "object", "properties": properties, "required": fields, "additionalProperties": false}) }
    }).collect();
    defs.push(meh_providers::ToolDefinition {
        name: "remote_list".into(),
        description: "List enabled remotes".into(),
        input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
    });
    defs.push(meh_providers::ToolDefinition { name: "remote_exec".into(), description: "Execute on a remote with user approval and per-remote ReadOnly, Ask, or Allow policy".into(), input_schema: json!({"type":"object","properties":{"remote_id":{"type":"string"},"command":{"type":"string"},"timeout_secs":{"type":"integer","minimum":1,"maximum":600}},"required":["remote_id","command"],"additionalProperties":false}) });
    if let Some(shell) = defs.iter_mut().find(|d| d.name == "shell") {
        shell.input_schema["properties"]["background"] = json!({"type":"boolean", "description":"Run command in the background and return immediately with shell task ID (inspect/control via manage_shell or /shells)"});
    }
    defs.push(meh_providers::ToolDefinition { name: "manage_shell".into(), description: "Inspect or control background shells".into(), input_schema: json!({"type":"object","properties":{"action":{"type":"string","enum":["list","status","send_input","kill"]},"id":{"type":"string"},"input":{"type":"string"}},"required":["action"],"additionalProperties":false}) });
    defs.push(meh_providers::ToolDefinition { name: "spawn_subagent".into(), description: "Spawn a background subagent".into(), input_schema: json!({"type":"object","properties":{"provider_id":{"type":"string"},"model_id":{"type":"string"},"role":{"type":"string"},"prompt":{"type":"string"},"isolated_worktree":{"type":"boolean"}},"required":["prompt"],"additionalProperties":false}) });
    defs.push(meh_providers::ToolDefinition {
        name: "web_search".into(),
        description: "Search the web (RustXNG first, then Tavily/Brave/Exa/SearXNG/DuckDuckGo fallback). Returns numbered titles, URLs, snippets, and the backend used.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Search query"},
                "max_results": {"type": "integer", "minimum": 1, "maximum": 20, "description": "Number of results (default from config)"},
                "provider": {"type": "string", "enum": ["auto", "rustxng", "tavily", "brave", "exa", "searxng", "duckduckgo"], "description": "Backend; omit or 'auto' for the configured fallback chain"},
                "language": {"type": "string", "description": "Language code such as en or ja"},
                "time_range": {"type": "string", "enum": ["day", "week", "month", "year"]},
                "engines": {"type": "array", "items": {"type": "string"}, "description": "RustXNG/SearXNG engine names"},
                "include_domains": {"type": "array", "items": {"type": "string"}},
                "exclude_domains": {"type": "array", "items": {"type": "string"}},
                "include_raw_content": {"type": "boolean", "description": "Include page contents when the backend supports it"}
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    });
    defs.push(meh_providers::ToolDefinition {
        name: "update_ui_style".into(),
        description: "Change the Meow Harness terminal UI theme/style live (colors, presets, borders, density, header, spinner, labels, footer flags). Use when the user asks to change how the TUI looks. Partial updates; unspecified fields keep their current values.".into(),
        input_schema: update_ui_style_schema(),
    });
    defs.push(meh_providers::ToolDefinition {
        name: "request_secret".into(),
        description: "Request a sensitive credential (e.g. sudo password, token, PIN) from the user without exposing the value to the assistant. Returns only the env var name injected into subsequent shell commands (MEH_SECRET_<NAME> for delivery='env', or MEH_SECRET_FILE_<NAME> pointing to a 0600 temp file for delivery='file', usable e.g. as `sudo -S -p '' <cmd> < \"$MEH_SECRET_FILE_SUDO_PASSWORD\"`).".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Short identifier using letters, digits, _ or - (e.g. sudo_password, npm_token)"},
                "prompt": {"type": "string", "description": "Clear reason shown to the user"},
                "delivery": {"type": "string", "enum": ["env", "file"], "description": "How to deliver to shell commands (default: env; use file for sudo -S stdin)"},
                "scope": {"type": "string", "enum": ["once", "session", "persistent"], "description": "Suggested retention scope (user can override in the prompt)"}
            },
            "required": ["name", "prompt"],
            "additionalProperties": false
        }),
    });
    defs
}

/// Input schema for `update_ui_style`; every enum comes from the `meh-core` theme types.
fn update_ui_style_schema() -> serde_json::Value {
    use meh_core::theme::MAX_LABEL_CHARS;
    use meh_core::{
        BorderStyle, HeaderStyle, SpinnerStyle, ThemeAppearance, ThemeConfig, ThemePreset,
        UiDensity,
    };
    use serde_json::{json, Map, Value};

    fn choice<T: Copy>(values: &[T], label: fn(T) -> &'static str) -> Value {
        let labels: Vec<&str> = values.iter().map(|value| label(*value)).collect();
        json!({"type": "string", "enum": labels})
    }
    let presets: Vec<&str> = ThemePreset::all_named()
        .iter()
        .map(|preset| preset.slug())
        .chain(std::iter::once(ThemePreset::Custom.slug()))
        .collect();
    let slider = |max: u16, description: &str| json!({"type": "integer", "minimum": 0, "maximum": max, "description": description});
    let mut properties = Map::new();
    properties.insert(
        "reset".into(),
        json!({"type": "boolean", "description": "Start from the default theme before applying the other fields"}),
    );
    properties.insert(
        "preset".into(),
        json!({"type": "string", "enum": presets, "description": "Named color preset; its colors apply before explicit hue/saturation/lightness"}),
    );
    properties.insert("hue".into(), slider(360, "Hue in degrees"));
    properties.insert("saturation".into(), slider(100, "Saturation percentage"));
    properties.insert("lightness".into(), slider(100, "Lightness percentage"));
    properties.insert(
        "contrast_boost".into(),
        slider(50, "Contrast boost percentage"),
    );
    properties.insert(
        "appearance".into(),
        choice(ThemeAppearance::ALL, ThemeAppearance::label),
    );
    properties.insert(
        "border_style".into(),
        choice(BorderStyle::ALL, BorderStyle::label),
    );
    properties.insert("density".into(), choice(UiDensity::ALL, UiDensity::label));
    properties.insert(
        "header_style".into(),
        choice(HeaderStyle::ALL, HeaderStyle::label),
    );
    properties.insert(
        "spinner_style".into(),
        choice(SpinnerStyle::ALL, SpinnerStyle::label),
    );
    properties.insert(
        "prompt_symbol".into(),
        json!({"type": "string", "minLength": 1, "maxLength": meh_core::theme::MAX_PROMPT_SYMBOL_CHARS}),
    );
    properties.insert(
        "user_label".into(),
        json!({"type": "string", "minLength": 1, "maxLength": MAX_LABEL_CHARS}),
    );
    properties.insert(
        "assistant_label".into(),
        json!({"type": "string", "minLength": 1, "maxLength": MAX_LABEL_CHARS}),
    );
    for field in ["show_footer_hints", "show_timestamps", "show_token_bar"] {
        properties.insert(field.into(), json!({"type": "boolean"}));
    }
    for field in ThemeConfig::HEX_FIELDS {
        properties.insert(
            (*field).into(),
            json!({
                "type": ["string", "null"],
                "pattern": "^#?[0-9A-Fa-f]{6}$|^none$",
                "description": "#RRGGBB color; null or \"none\" clears the override"
            }),
        );
    }
    json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
        "description": "Partial theme update; omit fields to keep their current values."
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[test]
    fn additional_workspaces_support_absolute_paths_but_not_other_directories() {
        let base = std::env::temp_dir().join(format!("meh-workspaces-{}", uuid::Uuid::new_v4()));
        let root = base.join("main");
        let extra = base.join("extra");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&extra).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("same.txt"), "main").unwrap();
        fs::write(extra.join("same.txt"), "additional").unwrap();
        fs::write(outside.join("secret.txt"), "outside").unwrap();
        let mut tools = ToolEngine::with_additional_roots(
            &root,
            &[extra.clone(), extra.clone()],
            PermissionMode::AutoApprove,
        )
        .unwrap();
        assert_eq!(tools.read_file("same.txt").unwrap(), b"main");
        assert_eq!(
            tools.read_file(extra.join("same.txt")).unwrap(),
            b"additional"
        );
        tools
            .write_file(extra.join("new.txt"), b"new", false)
            .unwrap();
        assert_eq!(tools.grep(&extra, "additional").unwrap().len(), 1);
        assert_eq!(
            tools
                .glob(&format!("{}/*.txt", extra.display()))
                .unwrap()
                .len(),
            2
        );
        assert!(tools.read_file(outside.join("secret.txt")).is_err());
        assert!(tools.glob(&format!("{}/*.txt", outside.display())).is_err());
        assert!(tools
            .write_file(outside.join("new.txt"), b"bad", false)
            .is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, extra.join("escape")).unwrap();
            assert!(tools.read_file(extra.join("escape/secret.txt")).is_err());
            assert!(tools
                .write_file(extra.join("escape/new.txt"), b"bad", false)
                .is_err());
        }
        tools.undo(false).unwrap();
        assert!(!extra.join("new.txt").exists());
        assert!(ToolEngine::with_additional_roots(
            &root,
            &[PathBuf::from("relative")],
            PermissionMode::Ask
        )
        .is_err());
        assert!(ToolEngine::with_additional_roots(
            &root,
            &[base.join("missing")],
            PermissionMode::Ask
        )
        .is_err());
        assert!(ToolEngine::with_additional_roots(
            &root,
            &[root.join("same.txt")],
            PermissionMode::Ask
        )
        .is_err());
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn permission_modes_and_overrides_gate_operations() {
        assert_eq!(
            permission(PermissionMode::Ask, ToolAccess::Shell),
            PermissionDecision::Ask
        );
        assert_eq!(
            permission(PermissionMode::AutoApprove, ToolAccess::Shell),
            PermissionDecision::Ask
        );
        assert_eq!(
            permission(PermissionMode::FullAccess, ToolAccess::Edit),
            PermissionDecision::Allow
        );

        let root = std::env::temp_dir().join(format!("meh-perm-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("note.txt"), "hello").unwrap();
        let mut policy = PermissionPolicy::from_mode(PermissionMode::AutoApprove);
        policy.set_override_for_key("write_file", crate::ToolPermissionOverride::Deny);
        policy.set_override_for_key("shell", crate::ToolPermissionOverride::Allow);
        policy.set_override_for_key("read_file", crate::ToolPermissionOverride::Ask);
        let mut engine = ToolEngine::with_policy(&root, &[], policy).unwrap();
        assert_eq!(
            engine.decision_for("write_file"),
            Some(PermissionDecision::Deny)
        );
        assert_eq!(
            engine.decision_for("edit_file"),
            Some(PermissionDecision::Allow)
        );
        assert_eq!(
            engine.decision_for("shell"),
            Some(PermissionDecision::Allow)
        );
        assert!(engine.write_file("x.txt", b"no", true).is_err());
        assert!(engine
            .edit_file("note.txt", "hello", "world", false)
            .is_ok());
        assert!(engine.read_file("note.txt").is_err());
        assert_eq!(
            engine.read_file_with_approval("note.txt", true).unwrap(),
            b"world"
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn edit_undo_preserves_external_changes() {
        let root = std::env::temp_dir().join(format!("meh-tools-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::new(&root, PermissionMode::AutoApprove).unwrap();
        engine.write_file("a", b"one", false).unwrap();
        engine.edit_file("a", "one", "two", false).unwrap();
        engine.undo(false).unwrap();
        assert_eq!(engine.read_file("a").unwrap(), b"one");
        assert_eq!(engine.glob("*").unwrap().len(), 1);
        assert_eq!(engine.grep(".", "one").unwrap()[0].1, 1);
        assert!(engine.diff().unwrap().contains("+one"));
        fs::write(root.join("a"), b"external").unwrap();
        assert!(engine.undo(false).is_err());
        assert!(engine.write_file("../escape", b"x", false).is_err());
        assert!(engine
            .execute(
                "write_file",
                &serde_json::json!({"path": "b", "content": "x"}),
                false
            )
            .is_ok());
        assert!(engine
            .execute(
                "shell",
                &serde_json::json!({"command": "echo denied"}),
                false
            )
            .is_err());
        assert!(engine
            .execute("missing", &serde_json::json!({}), true)
            .is_err());
        fs::remove_dir_all(root).unwrap();
    }
    /// Serve one canned HTTP response; returns base URL and the captured raw request.
    pub(crate) fn one_shot_http(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = vec![0; 16384];
            let n = stream.read(&mut buf).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (url, handle)
    }

    fn web_engine(policy: PermissionPolicy, rustxng_url: &str) -> (ToolEngine, PathBuf) {
        let root = std::env::temp_dir().join(format!("meh-ws-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let mut engine = ToolEngine::with_policy(&root, &[], policy).unwrap();
        engine.set_web_search_config(meh_config::WebSearchConfig {
            provider: "rustxng".into(),
            rustxng_url: rustxng_url.into(),
            ..Default::default()
        });
        (engine, root)
    }

    #[test]
    fn web_search_obeys_permission_overrides() {
        use meh_core::ToolPermissionOverride;
        let args = serde_json::json!({"query": "rust"});
        for (override_, approved) in [
            (ToolPermissionOverride::Deny, true),
            (ToolPermissionOverride::Ask, false),
        ] {
            let mut policy = PermissionPolicy::from_mode(PermissionMode::FullAccess);
            policy.tool_overrides.insert("web_search".into(), override_);
            // Port 9 on localhost is never contacted: authorization fails first.
            let (mut engine, root) = web_engine(policy, "http://127.0.0.1:9");
            let err = engine.execute("web_search", &args, approved).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            fs::remove_dir_all(root).unwrap();
        }
        for override_ in [ToolPermissionOverride::Ask, ToolPermissionOverride::Allow] {
            let (url, server) = one_shot_http(
                r#"{"results":[{"title":"Rust","url":"https://www.rust-lang.org/","content":"A language"}]}"#,
            );
            let mut policy = PermissionPolicy::from_mode(PermissionMode::Ask);
            policy.tool_overrides.insert("web_search".into(), override_);
            let (mut engine, root) = web_engine(policy, &url);
            let out = engine.execute("web_search", &args, true).unwrap();
            assert!(out.contains("https://www.rust-lang.org/"), "{out}");
            assert!(out.contains("rustxng"), "{out}");
            assert!(server.join().unwrap().starts_with("GET /search?q=rust"));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn web_search_redacts_vault_secrets_and_caps_output() {
        let (url, server) = one_shot_http(
            r#"{"results":[{"title":"leak hunter2-secret-value","url":"https://e.com/","content":"x"}]}"#,
        );
        let (mut engine, root) = web_engine(
            PermissionPolicy::from_mode(PermissionMode::FullAccess),
            &url,
        );
        engine
            .secrets_mut()
            .store(
                "token",
                "hunter2-secret-value",
                meh_core::SecretScope::Session,
                meh_core::SecretDelivery::Env,
                "test",
            )
            .unwrap();
        let out = engine
            .execute("web_search", &serde_json::json!({"query": "q"}), false)
            .unwrap();
        assert!(!out.contains("hunter2-secret-value"), "{out}");
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();

        let capped = cap_output("é".repeat(10), 5);
        assert!(capped.starts_with("éé"));
        assert!(capped.ends_with("…[truncated]"));
    }

    #[test]
    fn web_search_rejects_bad_arguments_and_is_defined() {
        let (mut engine, root) = web_engine(
            PermissionPolicy::from_mode(PermissionMode::FullAccess),
            "http://127.0.0.1:9",
        );
        for args in [
            serde_json::json!({}),
            serde_json::json!({"query": "q", "bogus": 1}),
        ] {
            let err = engine.execute("web_search", &args, false).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        fs::remove_dir_all(root).unwrap();
        let def = definitions()
            .into_iter()
            .find(|d| d.name == "web_search")
            .expect("web_search tool definition");
        assert_eq!(def.input_schema["required"], serde_json::json!(["query"]));
        assert_eq!(def.input_schema["properties"]["max_results"]["maximum"], 20);
    }

    #[test]
    fn update_ui_style_schema_covers_every_theme_field() {
        let def = definitions()
            .into_iter()
            .find(|d| d.name == "update_ui_style")
            .expect("update_ui_style tool definition");
        let schema = &def.input_schema;
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("required").is_none());
        let properties = schema["properties"].as_object().unwrap();
        for field in meh_core::ThemeConfig::FIELD_NAMES {
            assert!(properties.contains_key(*field), "missing {field}");
        }
        assert!(properties.contains_key("reset"));
        assert_eq!(
            properties.len(),
            meh_core::ThemeConfig::FIELD_NAMES.len() + 1
        );
        assert_eq!(properties["hue"]["maximum"], 360);
        assert_eq!(properties["contrast_boost"]["maximum"], 50);
        assert!(properties["preset"]["enum"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("custom")));
        assert!(properties["border_style"]["enum"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("double")));
        assert_eq!(
            properties["accent_hex"]["type"],
            serde_json::json!(["string", "null"])
        );
    }

    #[test]
    fn update_ui_style_requires_sink_and_respects_permissions() {
        use crate::ui_style::{MemoryUiStyleSink, UiStyleSink};
        use meh_core::{BorderStyle, ThemeConfig, ToolPermissionOverride};
        use std::sync::Arc;

        let root = std::env::temp_dir().join(format!("meh-style-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let args = serde_json::json!({"border_style": "double"});

        // Without a sink the tool is reported as unavailable, even when authorized.
        let mut engine = ToolEngine::new(&root, PermissionMode::Ask).unwrap();
        let err = engine.execute("update_ui_style", &args, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);

        // Read access is allowed in Ask mode without approval.
        let sink = Arc::new(MemoryUiStyleSink::new(ThemeConfig::default()));
        engine.set_ui_style_sink(sink.clone());
        let text = engine.execute("update_ui_style", &args, false).unwrap();
        assert_eq!(
            text,
            "Updated UI style: border_style: rounded → double. Preset: Sakura Blush."
        );
        assert_eq!(sink.applied().len(), 1);
        assert_eq!(sink.current().border_style, BorderStyle::Double);

        // Invalid patches never reach the sink.
        let err = engine
            .execute("update_ui_style", &serde_json::json!({"hue": 999}), true)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(sink.applied().len(), 1);

        // A Deny override blocks the change even with approval.
        let mut policy = PermissionPolicy::from_mode(PermissionMode::Ask);
        policy.set_override_for_key("update_ui_style", ToolPermissionOverride::Deny);
        let mut denied = ToolEngine::with_policy(&root, &[], policy).unwrap();
        denied.set_ui_style_sink(sink.clone());
        let err = denied.execute("update_ui_style", &args, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(sink.applied().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    fn remote_tool_engine(policy: PermissionPolicy) -> (ToolEngine, PathBuf) {
        let root = std::env::temp_dir().join(format!("meh-remote-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let mut engine = ToolEngine::with_policy(&root, &[], policy).unwrap();
        let mut ask = meh_core::RemoteHostConfig::new("ask", "deploy", "ask.example.com");
        ask.access_mode = meh_core::RemoteAccessMode::Ask;
        let mut ro = meh_core::RemoteHostConfig::new("ro", "deploy", "ro.example.com");
        ro.access_mode = meh_core::RemoteAccessMode::ReadOnly;
        let mut allow = meh_core::RemoteHostConfig::new("allow", "deploy", "allow.example.com");
        allow.access_mode = meh_core::RemoteAccessMode::Allow;
        allow.identity_file = Some(PathBuf::from("/home/u/.ssh/id_ed25519"));
        let mut off = meh_core::RemoteHostConfig::new("off", "deploy", "off.example.com");
        off.access_mode = meh_core::RemoteAccessMode::Allow;
        off.enabled = false;
        engine.set_remotes(vec![ask, ro, allow, off]);
        (engine, root)
    }

    #[test]
    fn remote_exec_uses_stricter_of_global_and_per_remote_mode() {
        use PermissionDecision::{Allow, Ask, Deny};
        let call = |id: &str| serde_json::json!({"remote_id": id, "command": "uptime"});
        let mut deny = PermissionPolicy::from_mode(PermissionMode::FullAccess);
        deny.set_override_for_key("remote_exec", meh_core::ToolPermissionOverride::Deny);
        let cases = [
            (
                PermissionPolicy::from_mode(PermissionMode::FullAccess),
                "ask",
                Ask,
            ),
            (
                PermissionPolicy::from_mode(PermissionMode::FullAccess),
                "ro",
                Ask,
            ),
            (
                PermissionPolicy::from_mode(PermissionMode::FullAccess),
                "allow",
                Allow,
            ),
            (
                PermissionPolicy::from_mode(PermissionMode::FullAccess),
                "off",
                Deny,
            ),
            (
                PermissionPolicy::from_mode(PermissionMode::FullAccess),
                "nope",
                Deny,
            ),
            (
                PermissionPolicy::from_mode(PermissionMode::Ask),
                "allow",
                Ask,
            ),
            (
                PermissionPolicy::from_mode(PermissionMode::AutoApprove),
                "allow",
                Ask,
            ),
            (deny, "allow", Deny),
            (PermissionPolicy::read_only_plan(), "allow", Deny),
            (PermissionPolicy::read_only_plan(), "ask", Deny),
        ];
        for (policy, id, expected) in cases {
            let label = format!("{:?}/{id}", policy.mode);
            let (mut engine, root) = remote_tool_engine(policy);
            assert_eq!(
                engine.effective_decision("remote_exec", &call(id)),
                Some(expected),
                "{label}"
            );
            if expected != Allow {
                // Without approval (or when denied), execution is refused before ssh runs.
                let err = engine.execute("remote_exec", &call(id), false).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{label}");
            }
            if expected == Deny {
                let err = engine.execute("remote_exec", &call(id), true).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{label}");
            }
            fs::remove_dir_all(root).unwrap();
        }
        let (engine, root) =
            remote_tool_engine(PermissionPolicy::from_mode(PermissionMode::FullAccess));
        assert_eq!(
            engine.effective_decision("read_file", &serde_json::json!({})),
            engine.decision_for("read_file")
        );
        assert_eq!(
            engine.effective_decision("remote_exec", &serde_json::json!({"command": "ls"})),
            Some(Deny),
            "missing remote_id"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_list_hides_disabled_remotes_and_key_paths() {
        let (mut engine, root) =
            remote_tool_engine(PermissionPolicy::from_mode(PermissionMode::Ask));
        let out = engine
            .execute("remote_list", &serde_json::json!({}), false)
            .unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        let ids: Vec<_> = list.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["ask", "ro", "allow"]);
        assert_eq!(list[2]["identity_file_configured"], true);
        assert_eq!(list[1]["access_mode"], "read-only");
        assert!(!out.contains("id_ed25519"), "{out}");
        assert!(definitions().iter().any(|d| d.name == "remote_list"));
        let exec = definitions()
            .into_iter()
            .find(|d| d.name == "remote_exec")
            .unwrap();
        assert_eq!(
            exec.input_schema["required"],
            serde_json::json!(["remote_id", "command"])
        );
        fs::remove_dir_all(root).unwrap();
    }
}
