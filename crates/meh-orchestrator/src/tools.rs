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
    additional_roots: Vec<PathBuf>,
    policy: PermissionPolicy,
    checkpoints: Vec<Checkpoint>,
    secrets: crate::secrets::SecretVault,
}
impl ToolEngine {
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
            additional_roots,
            policy,
            checkpoints: Vec::new(),
            secrets: crate::secrets::SecretVault::default(),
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
                let (status, stdout, stderr) = self.shell_redacted(arg("command")?, approved)?;
                Ok(format!(
                    "exit: {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                ))
            }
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

#[cfg(test)]
mod tests {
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
}
