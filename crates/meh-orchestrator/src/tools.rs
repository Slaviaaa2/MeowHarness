//! Permission-gated filesystem and shell operations with undo checkpoints.
pub use crate::{PermissionDecision, PermissionMode, PermissionPolicy, ToolAccess};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// `read_file` returns at most this many bytes per call; use `offset`/`limit` for the rest.
const READ_FILE_MAX_BYTES: usize = 128 * 1024;
/// `grep` stops after this many matching lines.
const GREP_MAX_MATCHES: usize = 200;
/// Matching lines longer than this are shortened in `grep` output.
const GREP_MAX_LINE_CHARS: usize = 300;
/// Files larger than this are not searched by `grep` (generated or binary data).
const GREP_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Directory names `grep` never descends into: VCS metadata, dependencies, build output.
const GREP_SKIPPED_DIRS: [&str; 3] = ["node_modules", "target", "__pycache__"];
/// `grep` stops scanning after this many matching lines.
const GREP_SCAN_LIMIT: usize = 5_000;
/// `glob` returns at most this many paths.
const GLOB_MAX_RESULTS: usize = 500;
/// Path components `glob` leaves out unless the pattern names them.
const GLOB_SKIPPED_DIRS: [&str; 4] = [".git", "node_modules", "target", "__pycache__"];
/// Default and maximum wall-clock limit for a foreground `shell` command.
const SHELL_DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
const SHELL_MAX_TIMEOUT_SECS: u64 = 3600;
/// Each of stdout/stderr is clipped to this many bytes (head and tail kept).
const SHELL_MAX_STREAM_BYTES: usize = 32 * 1024;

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
    /// Whether the host can prompt the user for `request_secret`.
    secret_prompts: bool,
    /// Set by the host while a turn runs; a running foreground command is killed when it flips.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Checklist maintained by the model through `todo_write`.
    todos: Vec<TodoItem>,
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
    /// Hide `request_secret` from the model when the host cannot prompt for secrets.
    pub fn set_secret_prompts(&mut self, available: bool) {
        self.secret_prompts = available;
    }
    /// Cancellation flag of the running turn; foreground `shell` commands stop when it is set.
    pub fn set_cancel_flag(
        &mut self,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) {
        self.cancel = cancel;
    }
    /// The model's current `todo_write` checklist.
    pub fn todos(&self) -> &[TodoItem] {
        &self.todos
    }
    /// Restore a checklist (resumed sessions).
    pub fn set_todos(&mut self, todos: Vec<TodoItem>) {
        self.todos = todos;
    }
    /// Tool schemas the model may use in this session: tools whose backing service is not
    /// configured (UI style sink, remotes, subagents, secret prompts) are left out.
    pub fn available_definitions(&self) -> Vec<meh_providers::ToolDefinition> {
        definitions()
            .into_iter()
            .filter(|d| match d.name.as_str() {
                "update_ui_style" => self.ui_style_sink.is_some(),
                "remote_list" | "remote_exec" => self.remotes.iter().any(|r| r.enabled),
                "spawn_subagent" => self.subagent_spawner.is_some(),
                "request_secret" => self.secret_prompts,
                _ => true,
            })
            .collect()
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
            secret_prompts: true,
            cancel: None,
            todos: Vec::new(),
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
        // `resolve` already confined the nearest existing ancestor to the workspace.
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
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
        self.edit_file_with(path, old, new, false, approved)
            .map(|_| ())
    }
    /// Replace `old` with `new` (exactly once unless `replace_all`) and return how many
    /// occurrences changed. Tolerates two common model slips: `read_file` line-number prefixes
    /// copied into `old`/`new`, and `\n` line endings against a CRLF file.
    pub fn edit_file_with(
        &mut self,
        path: impl AsRef<Path>,
        old: &str,
        new: &str,
        replace_all: bool,
        approved: bool,
    ) -> io::Result<usize> {
        self.authorize_tool("edit_file", approved)?;
        if old.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "`old` is empty; use write_file to create a file",
            ));
        }
        if old == new {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "`old` and `new` are identical; nothing to change",
            ));
        }
        let text = String::from_utf8(self.read_file_inner(path.as_ref())?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut candidates = vec![(old.to_string(), new.to_string())];
        if let Some(stripped) = strip_line_numbers(old) {
            let new = strip_line_numbers(new).unwrap_or_else(|| new.to_string());
            candidates.push((stripped, new));
        }
        if text.contains("\r\n") {
            let crlf: Vec<_> = candidates
                .iter()
                .map(|(o, n)| (to_crlf(o), to_crlf(n)))
                .collect();
            candidates.extend(crlf);
        }
        let (old, new, found) = candidates
            .into_iter()
            .map(|(o, n)| {
                let found = text.matches(o.as_str()).count();
                (o, n, found)
            })
            .find(|(_, _, found)| *found > 0)
            .unwrap_or_default();
        if found == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "`old` was not found; read the file again and copy the exact text, including whitespace (without line-number prefixes)",
            ));
        }
        if found > 1 && !replace_all {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "`old` matches {found} places; include more surrounding lines so it is unique, or set replace_all"
                ),
            ));
        }
        let updated = if replace_all {
            text.replace(&old, &new)
        } else {
            text.replacen(&old, &new, 1)
        };
        self.write_file_inner(path.as_ref(), updated.as_bytes())?;
        Ok(if replace_all { found } else { 1 })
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
            let skipped = path
                .strip_prefix(&self.root)
                .unwrap_or(&path)
                .components()
                .any(|c| {
                    let c = c.as_os_str().to_string_lossy();
                    GLOB_SKIPPED_DIRS.contains(&c.as_ref()) && !pattern.contains(c.as_ref())
                });
            if !skipped && self.contains_resolved(&path.canonicalize()?) {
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
        let query = GrepQuery {
            pattern: needle,
            literal: true,
            ..GrepQuery::default()
        };
        self.search(directory, &query, approved)
    }
    /// Search a file, or regular files under a directory (hidden, dependency and build
    /// directories skipped; symlinked directories not followed), for lines matching `query`.
    pub fn search(
        &self,
        path: impl AsRef<Path>,
        query: &GrepQuery<'_>,
        approved: bool,
    ) -> io::Result<Vec<(PathBuf, usize, String)>> {
        self.authorize_tool("grep", approved)?;
        let source = if query.literal {
            regex::escape(query.pattern)
        } else {
            query.pattern.to_string()
        };
        let regex = regex::RegexBuilder::new(&source)
            .case_insensitive(query.case_insensitive)
            .size_limit(1 << 22)
            .build()
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid regex ({e}); escape special characters or set literal=true"),
                )
            })?;
        let include = match query.include {
            Some(include) => Some(IncludeFilter::new(include)?),
            None => None,
        };
        let start = self.resolve(path.as_ref())?;
        let mut pending = Vec::new();
        let mut files = Vec::new();
        if fs::metadata(&start)?.is_file() {
            files.push(start);
        } else {
            pending.push(start);
        }
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if kind.is_dir() {
                    if !name.starts_with('.') && !GREP_SKIPPED_DIRS.contains(&name.as_ref()) {
                        pending.push(entry.path());
                    }
                } else if kind.is_file() {
                    let relative = entry.path();
                    let relative = relative.strip_prefix(&self.root).unwrap_or(&relative);
                    if include.as_ref().is_none_or(|f| f.matches(relative)) {
                        files.push(entry.path());
                    }
                }
            }
        }
        files.sort();
        let mut matches = Vec::new();
        for file in files {
            if fs::metadata(&file)?.len() > GREP_MAX_FILE_BYTES {
                continue;
            }
            let content = match fs::read_to_string(&file) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
                Err(e) => return Err(e),
            };
            for (index, line) in content.lines().enumerate() {
                if regex.is_match(line) {
                    matches.push((file.clone(), index + 1, line.to_owned()));
                    if matches.len() >= GREP_SCAN_LIMIT {
                        return Ok(matches);
                    }
                }
            }
        }
        Ok(matches)
    }
    /// `grep` results as compact `path:line: text` lines relative to the workspace root.
    fn format_grep(&self, matches: Vec<(PathBuf, usize, String)>) -> String {
        if matches.is_empty() {
            return "No matches.".into();
        }
        let total = matches.len();
        let mut out = String::new();
        for (path, line, text) in matches.into_iter().take(GREP_MAX_MATCHES) {
            let shown = path
                .strip_prefix(&self.root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let text = text.trim_end();
            let mut clipped: String = text.chars().take(GREP_MAX_LINE_CHARS).collect();
            if clipped.len() < text.len() {
                clipped.push('…');
            }
            out.push_str(&format!("{shown}:{line}: {clipped}\n"));
        }
        if total > GREP_MAX_MATCHES {
            let total = if total >= GREP_SCAN_LIMIT {
                format!("{total}+")
            } else {
                total.to_string()
            };
            out.push_str(&format!(
                "[showing {GREP_MAX_MATCHES} of {total} matches; narrow `path`, `include` or `pattern`]\n"
            ));
        }
        out
    }
    pub fn shell(&self, command: &str, approved: bool) -> io::Result<std::process::Output> {
        self.authorize_tool("shell", approved)?;
        let mut process = shell_command(command, &self.root);
        let prepared = self.secrets.prepare_shell_env()?;
        prepared.apply(&mut process);
        process.output()
    }
    /// Execute a shell command with injected secrets and a wall-clock limit, redact any leaked
    /// secret values from stdout/stderr, and immediately expire `SecretScope::Once` entries.
    /// The exit status is `None` when the command was killed at `timeout`.
    pub fn shell_redacted(
        &mut self,
        command: &str,
        approved: bool,
        timeout: Duration,
    ) -> io::Result<(Option<std::process::ExitStatus>, String, String)> {
        self.authorize_tool("shell", approved)?;
        let mut process = shell_command(command, &self.root);
        let prepared = self.secrets.prepare_shell_env()?;
        prepared.apply(&mut process);
        let (status, stdout, stderr) =
            output_with_timeout(process, timeout, self.cancel.as_deref())?;
        let stdout = self
            .secrets
            .redact_output(&String::from_utf8_lossy(&stdout));
        let stderr = self
            .secrets
            .redact_output(&String::from_utf8_lossy(&stderr));
        prepared.consume_once(&mut self.secrets);
        Ok((status, stdout, stderr))
    }
}

/// Run `process` with null stdin, capturing both streams, and kill it (with its process
/// group on Unix) once `timeout` elapses. Background children that keep the pipes open
/// cannot stall the caller past the deadline.
fn output_with_timeout(
    mut process: Command,
    timeout: Duration,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<(Option<std::process::ExitStatus>, Vec<u8>, Vec<u8>)> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::mpsc;
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    let mut child = process.spawn()?;
    let (tx, rx) = mpsc::channel();
    for (index, pipe) in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buffer);
            }
            let _ = tx.send((index, buffer));
        });
    }
    drop(tx);
    let kill_group = |child: &mut std::process::Child| {
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: signalling our own child's process group has no memory-safety effects.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
    };
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        let cancelled = cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
        if cancelled || std::time::Instant::now() >= deadline {
            kill_group(&mut child);
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut streams = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok((index, buffer)) => streams[index] = buffer,
            Err(_) => {
                // A detached grandchild still holds a pipe; stop it and keep what arrived.
                kill_group(&mut child);
                if let Ok((index, buffer)) = rx.recv_timeout(Duration::from_millis(500)) {
                    streams[index] = buffer;
                }
                break;
            }
        }
    }
    let [stdout, stderr] = streams;
    Ok((status, stdout, stderr))
}

/// Keep the head and tail of a long stream (build errors usually sit at the end).
fn clip_middle(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut head = limit / 4;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - (limit - head);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n…[{} bytes omitted]…\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

/// Select a line window from a file, number its lines (`cat -n` style: right-aligned number,
/// tab, text) and cap its size, telling the model how to continue.
fn read_window(text: &str, offset: Option<u64>, limit: Option<u64>) -> String {
    let total = text.lines().count();
    if total == 0 {
        return "(empty file)\n".into();
    }
    let start = offset.unwrap_or(1).max(1) as usize;
    if start > total {
        return format!("[offset {start} is past the end; the file has {total} lines]\n");
    }
    let mut out = String::new();
    let mut last = start.saturating_sub(1);
    for (index, line) in text
        .lines()
        .enumerate()
        .skip(start - 1)
        .take(limit.map_or(usize::MAX, |l| l.max(1) as usize))
    {
        let numbered = format!("{:>6}\t{line}\n", index + 1);
        if out.len() + numbered.len() > READ_FILE_MAX_BYTES {
            break;
        }
        out.push_str(&numbered);
        last = index + 1;
    }
    if last < total {
        out.push_str(&format!(
            "[lines {start}-{last} of {total}; continue with offset={}]\n",
            last + 1
        ));
    }
    out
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

/// `old` text copied from `read_file` output with its line-number prefixes (every non-empty
/// line starts with `<spaces><digits><tab>`), with the prefixes removed.
fn strip_line_numbers(text: &str) -> Option<String> {
    let mut any = false;
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.is_empty() {
            out.push(line);
            continue;
        }
        let trimmed = line.trim_start_matches(' ');
        let digits = trimmed.len()
            - trimmed
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        let rest = &trimmed[digits..];
        if digits == 0 || !rest.starts_with('\t') {
            return None;
        }
        any = true;
        out.push(&rest[1..]);
    }
    any.then(|| out.join("\n"))
}

fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Optional search parameters of [`ToolEngine::search`].
#[derive(Debug, Clone, Default)]
pub struct GrepQuery<'a> {
    /// Regular expression (Rust `regex` syntax), or literal text when `literal`.
    pub pattern: &'a str,
    pub literal: bool,
    pub case_insensitive: bool,
    /// Glob limiting which files are searched: `*.rs` matches file names, `src/**/*.ts` paths
    /// relative to the workspace root; `{a,b}` alternatives are expanded.
    pub include: Option<&'a str>,
}

struct IncludeFilter(Vec<(glob::Pattern, bool)>);

impl IncludeFilter {
    fn new(spec: &str) -> io::Result<Self> {
        let mut patterns = Vec::new();
        for expanded in expand_braces(spec) {
            let by_path = expanded.contains('/');
            let pattern = glob::Pattern::new(&expanded).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid include glob: {e}"),
                )
            })?;
            patterns.push((pattern, by_path));
        }
        Ok(Self(patterns))
    }
    fn matches(&self, relative: &Path) -> bool {
        let name = relative
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        self.0.iter().any(|(pattern, by_path)| {
            if *by_path {
                pattern.matches_path(relative)
            } else {
                pattern.matches(&name)
            }
        })
    }
}

/// `*.{rs,toml}` → `["*.rs", "*.toml"]` (one level, first group).
fn expand_braces(spec: &str) -> Vec<String> {
    let (Some(open), Some(close)) = (spec.find('{'), spec.find('}')) else {
        return vec![spec.to_string()];
    };
    if close < open {
        return vec![spec.to_string()];
    }
    let (head, tail) = (&spec[..open], &spec[close + 1..]);
    spec[open + 1..close]
        .split(',')
        .flat_map(|choice| expand_braces(&format!("{head}{choice}{tail}")))
        .collect()
}

/// One checklist item of `todo_write`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// The checklist of `todo_write` arguments.
pub fn parse_todos(args: &serde_json::Value) -> io::Result<Vec<TodoItem>> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_string());
    let items = args
        .get("todos")
        .and_then(|v| v.as_array())
        .ok_or_else(|| invalid("missing array argument: todos"))?;
    let mut todos = Vec::with_capacity(items.len());
    for item in items {
        let content = item
            .get("content")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .ok_or_else(|| invalid("every todo needs non-empty `content`"))?;
        let status = match item.get("status").and_then(|v| v.as_str()) {
            Some("pending") | None => TodoStatus::Pending,
            Some("in_progress") => TodoStatus::InProgress,
            Some("completed") => TodoStatus::Completed,
            Some(_) => {
                return Err(invalid(
                    "`status` must be pending, in_progress or completed",
                ))
            }
        };
        todos.push(TodoItem {
            content: content.to_string(),
            status,
        });
    }
    Ok(todos)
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
            "read_file" => {
                let bytes = self.read_file_with_approval(arg("path")?, approved)?;
                let text = String::from_utf8(bytes).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "file is not UTF-8 text (binary?); inspect it with shell instead",
                    )
                })?;
                let line_arg = |name| args.get(name).and_then(serde_json::Value::as_u64);
                Ok(read_window(&text, line_arg("offset"), line_arg("limit")))
            }
            "write_file" => {
                let path = arg("path")?;
                let content = arg("content")?;
                let existed = self.resolve(Path::new(path)).is_ok_and(|p| p.exists());
                self.write_file(path, content.as_bytes(), approved)?;
                Ok(format!(
                    "{} {path} ({} lines)",
                    if existed { "Overwrote" } else { "Created" },
                    content.lines().count()
                ))
            }
            "edit_file" => {
                let path = arg("path")?;
                let replace_all = args
                    .get("replace_all")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let count =
                    self.edit_file_with(path, arg("old")?, arg("new")?, replace_all, approved)?;
                Ok(format!(
                    "Edited {path} ({count} replacement{})",
                    if count == 1 { "" } else { "s" }
                ))
            }
            "todo_write" => {
                self.authorize_tool("todo_write", approved)?;
                self.todos = parse_todos(args)?;
                let done = self
                    .todos
                    .iter()
                    .filter(|t| t.status == TodoStatus::Completed)
                    .count();
                let mut out = format!("Todo list updated ({done}/{} done):\n", self.todos.len());
                for todo in &self.todos {
                    let mark = match todo.status {
                        TodoStatus::Pending => "[ ]",
                        TodoStatus::InProgress => "[~]",
                        TodoStatus::Completed => "[x]",
                    };
                    out.push_str(&format!("{mark} {}\n", todo.content));
                }
                Ok(out)
            }
            "glob" => {
                let paths = self.glob_with_approval(arg("pattern")?, approved)?;
                if paths.is_empty() {
                    return Ok("No files matched.".into());
                }
                let mut out: Vec<String> = paths
                    .iter()
                    .take(GLOB_MAX_RESULTS)
                    .map(|path| {
                        path.strip_prefix(&self.root)
                            .unwrap_or(path)
                            .display()
                            .to_string()
                    })
                    .collect();
                if paths.len() > GLOB_MAX_RESULTS {
                    out.push(format!(
                        "[showing {GLOB_MAX_RESULTS} of {} paths; use a narrower pattern]",
                        paths.len()
                    ));
                }
                Ok(out.join("\n"))
            }
            "grep" => {
                let text = |name: &str| args.get(name).and_then(serde_json::Value::as_str);
                let flag = |name: &str| {
                    args.get(name)
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                };
                // `needle`/`directory` are the original literal-search arguments.
                let (pattern, literal) = match (text("pattern"), text("needle")) {
                    (Some(pattern), _) => (pattern, flag("literal")),
                    (None, Some(needle)) => (needle, true),
                    (None, None) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "missing string argument: pattern",
                        ))
                    }
                };
                let query = GrepQuery {
                    pattern,
                    literal,
                    case_insensitive: flag("case_insensitive"),
                    include: text("include"),
                };
                let path = text("path").or_else(|| text("directory")).unwrap_or(".");
                let matches = self.search(path, &query, approved)?;
                Ok(self.format_grep(matches))
            }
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
                let timeout = args
                    .get("timeout_secs")
                    .and_then(serde_json::Value::as_u64)
                    .map(|secs| Duration::from_secs(secs.clamp(1, SHELL_MAX_TIMEOUT_SECS)))
                    .unwrap_or(SHELL_DEFAULT_TIMEOUT);
                let (status, stdout, stderr) =
                    self.shell_redacted(arg("command")?, approved, timeout)?;
                let cancelled = self
                    .cancel
                    .as_ref()
                    .is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
                let exit = match status {
                    Some(status) => status.to_string(),
                    None if cancelled => "killed: the user cancelled the turn".to_string(),
                    None => format!(
                        "killed after {}s timeout (use background=true for long-running processes)",
                        timeout.as_secs()
                    ),
                };
                Ok(format!(
                    "exit: {exit}\nstdout:\n{}\nstderr:\n{}",
                    clip_middle(&stdout, SHELL_MAX_STREAM_BYTES),
                    clip_middle(&stderr, SHELL_MAX_STREAM_BYTES)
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
    let string = |description: &str| json!({"type": "string", "description": description});
    let tool = |name: &str, description: &str, properties: serde_json::Value, required: &[&str]| {
        meh_providers::ToolDefinition {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false}),
        }
    };
    let mut defs = vec![
        tool(
            "read_file",
            "Read a UTF-8 text file. Output lines are numbered like `cat -n` (right-aligned line number, a tab, then the text); the number prefix is not part of the file. Files are returned in windows of up to 128 KiB; when cut, the output ends with the `offset` to continue from. Read a file before editing it.",
            json!({
                "path": string("File path, relative to the workspace root or absolute inside the workspace"),
                "offset": {"type": "integer", "minimum": 1, "description": "1-based line to start from (default 1)"},
                "limit": {"type": "integer", "minimum": 1, "description": "Maximum number of lines to return"}
            }),
            &["path"],
        ),
        tool(
            "write_file",
            "Create a file, or overwrite one with completely new content. Missing parent directories are created. To change part of an existing file use edit_file instead.",
            json!({
                "path": string("File path, relative to the workspace root or absolute inside the workspace"),
                "content": string("The complete new file content")
            }),
            &["path", "content"],
        ),
        tool(
            "edit_file",
            "Replace exact text in a file. `old` must match the file byte-for-byte, including indentation and blank lines, but without read_file's line-number prefixes. Unless `replace_all` is true, `old` must occur exactly once: include enough surrounding lines to make it unique. Read the file first; make several small edits rather than one huge one.",
            json!({
                "path": string("File path, relative to the workspace root or absolute inside the workspace"),
                "old": string("Exact existing text to replace"),
                "new": string("Replacement text (may be empty to delete)"),
                "replace_all": {"type": "boolean", "description": "Replace every occurrence instead of exactly one (default false)"}
            }),
            &["path", "old", "new"],
        ),
        tool(
            "glob",
            "Find files by glob pattern such as `src/**/*.rs` or `**/Cargo.toml` (sorted, up to 500 paths). .git, node_modules, target and __pycache__ are skipped unless the pattern names them.",
            json!({"pattern": string("Glob pattern relative to the workspace root")}),
            &["pattern"],
        ),
        tool(
            "grep",
            "Search file contents with a regular expression (Rust regex syntax, matched per line). Returns `path:line: text`, at most 200 matches. Hidden directories, node_modules, target and files over 2 MiB are skipped. Use `include` to limit file types and `path` to limit the directory.",
            json!({
                "pattern": string("Regular expression, e.g. `fn\\s+main` or `TODO|FIXME`"),
                "path": string("File or directory to search (default: workspace root)"),
                "include": string("Glob for files to search: `*.rs`, `*.{ts,tsx}`, or a path glob like `src/**/*.py`"),
                "case_insensitive": {"type": "boolean", "description": "Ignore case (default false)"},
                "literal": {"type": "boolean", "description": "Treat `pattern` as plain text instead of a regex (default false)"}
            }),
            &["pattern"],
        ),
        tool(
            "shell",
            "Run a shell command (sh -c / cmd /C) in the workspace root with no stdin. Returns the exit status with stdout and stderr (each clipped to 32 KiB, keeping head and tail). Foreground commands are killed after `timeout_secs` (default 300) or when the user cancels. Use `background: true` for servers, watchers and other processes that do not exit, then inspect them with manage_shell. Prefer read_file/grep/glob/edit_file over cat/grep/find/sed.",
            json!({
                "command": string("Command line to execute; use `cd dir && ...` to run elsewhere"),
                "timeout_secs": {"type": "integer", "minimum": 1, "maximum": SHELL_MAX_TIMEOUT_SECS, "description": "Foreground time limit in seconds (default 300)"},
                "background": {"type": "boolean", "description": "Start in the background and return its shell id immediately"}
            }),
            &["command"],
        ),
        tool(
            "manage_shell",
            "Inspect or control background shells started with `shell` and `background: true`: `list` all, `status` (recent output and state of one), `send_input` (write a line to its stdin), `kill`.",
            json!({
                "action": {"type": "string", "enum": ["list", "status", "send_input", "kill"]},
                "id": string("Shell id (for status, send_input and kill)"),
                "input": string("Text to send (for send_input)")
            }),
            &["action"],
        ),
        tool(
            "todo_write",
            "Create or replace your task checklist for the current request; the user sees it as a live plan. Use it for work with three or more steps: list the steps, keep exactly one `in_progress` while working, and mark each `completed` as soon as it is done. Send the full list every time. Skip it for simple one-step requests.",
            json!({
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {"type": "string", "description": "Short imperative description of the step"},
                            "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]}
                        },
                        "required": ["content", "status"],
                        "additionalProperties": false
                    }
                }
            }),
            &["todos"],
        ),
        tool(
            "remote_list",
            "List the SSH remotes configured for this workspace (id, target, access mode, working directory).",
            json!({}),
            &[],
        ),
        tool(
            "remote_exec",
            "Run a command on a configured SSH remote. Each remote has its own policy (ReadOnly, Ask or Allow); the user may be asked to approve.",
            json!({
                "remote_id": string("Remote id from remote_list"),
                "command": string("Command line to run on the remote"),
                "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 600}
            }),
            &["remote_id", "command"],
        ),
        tool(
            "spawn_subagent",
            "Start a background subagent (optionally on another provider/model, optionally in an isolated git worktree) for a self-contained task. Returns its id immediately; the result arrives later.",
            json!({
                "prompt": string("Complete, self-contained task description"),
                "role": string("Short role label, e.g. reviewer or worker"),
                "provider_id": string("Provider id (default: the configured default provider)"),
                "model_id": string("Model id (default: the provider's default model)"),
                "isolated_worktree": {"type": "boolean", "description": "Run in a separate git worktree"}
            }),
            &["prompt"],
        ),
    ];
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

#[cfg(test)]
mod agent_tool_tests {
    use super::*;
    use serde_json::json;

    fn engine(root: &Path) -> ToolEngine {
        ToolEngine::new(root, PermissionMode::FullAccess).unwrap()
    }

    #[test]
    fn grep_skips_vcs_dependency_and_build_dirs_and_reports_relative_lines() {
        let dir = tempfile::tempdir().unwrap();
        for sub in [".git", "target/debug", "node_modules/pkg", "src"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        for file in [".git/HEAD", "target/debug/x.rs", "node_modules/pkg/i.js"] {
            fs::write(dir.path().join(file), "needle\n").unwrap();
        }
        fs::write(dir.path().join("src/lib.rs"), "one\nfind the needle here\n").unwrap();
        let mut engine = engine(dir.path());
        let out = engine
            .execute("grep", &json!({"needle": "needle"}), false)
            .unwrap();
        assert_eq!(out, "src/lib.rs:2: find the needle here\n");
        let out = engine
            .execute("grep", &json!({"needle": "absent"}), false)
            .unwrap();
        assert_eq!(out, "No matches.");
    }

    #[test]
    fn read_file_numbers_lines_windows_large_files_and_reports_how_to_continue() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (1..=10).map(|n| format!("line {n}\n")).collect();
        fs::write(dir.path().join("f.txt"), &text).unwrap();
        let mut engine = engine(dir.path());
        let whole = engine
            .execute("read_file", &json!({"path": "f.txt"}), false)
            .unwrap();
        assert!(
            whole.starts_with("     1\tline 1\n     2\tline 2\n"),
            "{whole}"
        );
        assert!(whole.ends_with("    10\tline 10\n"), "{whole}");
        assert_eq!(
            engine
                .execute(
                    "read_file",
                    &json!({"path": "f.txt", "offset": 3, "limit": 2}),
                    false
                )
                .unwrap(),
            "     3\tline 3\n     4\tline 4\n[lines 3-4 of 10; continue with offset=5]\n"
        );
        fs::write(dir.path().join("empty.txt"), "").unwrap();
        assert_eq!(
            engine
                .execute("read_file", &json!({"path": "empty.txt"}), false)
                .unwrap(),
            "(empty file)\n"
        );
        let big = "x".repeat(1000) + "\n";
        fs::write(dir.path().join("big.txt"), big.repeat(400)).unwrap();
        let out = engine
            .execute("read_file", &json!({"path": "big.txt"}), false)
            .unwrap();
        assert!(out.len() <= READ_FILE_MAX_BYTES + 100);
        assert!(
            out.ends_with("of 400; continue with offset=131]\n"),
            "{}",
            &out[out.len() - 60..]
        );
    }

    #[test]
    fn grep_supports_regex_include_case_and_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.rs"), "fn main() {}\nFN other\n").unwrap();
        fs::write(dir.path().join("src/b.toml"), "fn = 1\n").unwrap();
        let mut engine = engine(dir.path());
        let out = engine
            .execute("grep", &json!({"pattern": "^fn\\s+\\w+\\("}), false)
            .unwrap();
        assert_eq!(out, "src/a.rs:1: fn main() {}\n");
        let out = engine
            .execute(
                "grep",
                &json!({"pattern": "fn", "include": "*.{rs,md}", "case_insensitive": true}),
                false,
            )
            .unwrap();
        assert_eq!(out, "src/a.rs:1: fn main() {}\nsrc/a.rs:2: FN other\n");
        let out = engine
            .execute(
                "grep",
                &json!({"pattern": "fn (", "literal": true, "path": "src/a.rs"}),
                false,
            )
            .unwrap_or_else(|e| e.to_string());
        assert_eq!(out, "No matches.");
        let err = engine
            .execute("grep", &json!({"pattern": "fn ("}), false)
            .unwrap_err();
        assert!(err.to_string().contains("invalid regex"), "{err}");
    }

    #[test]
    fn edit_file_tolerates_line_number_prefixes_crlf_and_supports_replace_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = engine(dir.path());
        fs::write(dir.path().join("a.txt"), "alpha\nbeta\nbeta\n").unwrap();
        let out = engine
            .execute(
                "edit_file",
                &json!({"path": "a.txt", "old": "     1\talpha\n     2\tbeta", "new": "     1\tALPHA\n     2\tbeta"}),
                false,
            )
            .unwrap();
        assert_eq!(out, "Edited a.txt (1 replacement)");
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ALPHA\nbeta\nbeta\n"
        );
        let out = engine
            .execute(
                "edit_file",
                &json!({"path": "a.txt", "old": "beta", "new": "gamma", "replace_all": true}),
                false,
            )
            .unwrap();
        assert_eq!(out, "Edited a.txt (2 replacements)");
        fs::write(dir.path().join("w.txt"), "one\r\ntwo\r\n").unwrap();
        engine
            .execute(
                "edit_file",
                &json!({"path": "w.txt", "old": "one\ntwo", "new": "1\n2"}),
                false,
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("w.txt")).unwrap(),
            "1\r\n2\r\n"
        );
    }

    #[test]
    fn todo_write_validates_and_keeps_the_checklist() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = engine(dir.path());
        let out = engine
            .execute(
                "todo_write",
                &json!({"todos": [
                    {"content": "Read code", "status": "completed"},
                    {"content": "Fix bug", "status": "in_progress"},
                    {"content": "Run tests", "status": "pending"}
                ]}),
                false,
            )
            .unwrap();
        assert_eq!(
            out,
            "Todo list updated (1/3 done):\n[x] Read code\n[~] Fix bug\n[ ] Run tests\n"
        );
        assert_eq!(engine.todos()[1].status, TodoStatus::InProgress);
        assert!(engine
            .execute(
                "todo_write",
                &json!({"todos": [{"content": "x", "status": "done"}]}),
                false
            )
            .is_err());
        assert_eq!(engine.todos().len(), 3);
    }

    #[test]
    fn unavailable_tools_are_not_offered() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = engine(dir.path());
        let names = |engine: &ToolEngine| -> Vec<String> {
            engine
                .available_definitions()
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        let offered = names(&engine);
        for hidden in [
            "update_ui_style",
            "remote_exec",
            "remote_list",
            "spawn_subagent",
        ] {
            assert!(!offered.iter().any(|n| n == hidden), "{hidden} offered");
        }
        assert!(offered.iter().any(|n| n == "request_secret"));
        assert!(offered.iter().any(|n| n == "todo_write"));
        engine.set_secret_prompts(false);
        assert!(!names(&engine).iter().any(|n| n == "request_secret"));
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_the_turn_kills_a_foreground_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = engine(dir.path());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        engine.set_cancel_flag(Some(cancel.clone()));
        let flag = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, std::sync::atomic::Ordering::Release);
        });
        let started = std::time::Instant::now();
        let out = engine
            .execute("shell", &json!({"command": "sleep 30"}), false)
            .unwrap();
        canceller.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            out.starts_with("exit: killed: the user cancelled the turn"),
            "{out}"
        );
    }

    #[test]
    fn write_creates_parents_and_edit_explains_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = engine(dir.path());
        engine
            .execute(
                "write_file",
                &json!({"path": "a/b/c.txt", "content": "x x"}),
                false,
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap(),
            "x x"
        );
        let err = engine
            .execute(
                "edit_file",
                &json!({"path": "a/b/c.txt", "old": "x", "new": "y"}),
                false,
            )
            .unwrap_err();
        assert!(err.to_string().contains("matches 2 places"), "{err}");
        let err = engine
            .execute(
                "edit_file",
                &json!({"path": "a/b/c.txt", "old": "z", "new": "y"}),
                false,
            )
            .unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn shell_commands_are_killed_at_their_timeout_and_output_is_clipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = engine(dir.path());
        let started = std::time::Instant::now();
        let out = engine
            .execute(
                "shell",
                &json!({"command": "echo before; sleep 30 & sleep 30", "timeout_secs": 1}),
                false,
            )
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(out.starts_with("exit: killed after 1s timeout"), "{out}");
        assert!(out.contains("before"), "{out}");
        let out = engine
            .execute("shell", &json!({"command": "yes | head -c 200000"}), false)
            .unwrap();
        assert!(out.starts_with("exit: exit status: 0"), "{}", &out[..40]);
        assert!(out.contains("bytes omitted"));
        assert!(out.len() < SHELL_MAX_STREAM_BYTES + 200);
    }

    #[test]
    fn clip_middle_keeps_head_and_tail_on_char_boundaries() {
        let text = format!("{}{}", "あ".repeat(100), "end");
        let clipped = clip_middle(&text, 64);
        assert!(clipped.starts_with('あ'));
        assert!(clipped.ends_with("end"));
        assert!(clipped.contains("bytes omitted"));
        assert_eq!(clip_middle("short", 64), "short");
    }
}
