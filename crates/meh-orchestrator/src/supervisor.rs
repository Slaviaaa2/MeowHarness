//! Routing independent subagent requests to configured adapters.
use crate::SubagentRequest;
use meh_providers::{CompletionRequest, CompletionResponse, ProviderAdapter};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub struct SubagentSupervisor {
    providers: HashMap<String, Arc<dyn ProviderAdapter>>,
    workspace: Option<PathBuf>,
    worktrees: Mutex<Vec<PathBuf>>,
}
impl SubagentSupervisor {
    pub fn register(&mut self, adapter: Arc<dyn ProviderAdapter>) {
        self.providers.insert(adapter.id().to_owned(), adapter);
    }
    /// Set the repository used for isolated worktrees.
    pub fn with_workspace(path: impl AsRef<Path>) -> meh_core::Result<Self> {
        Ok(Self {
            workspace: Some(path.as_ref().canonicalize()?),
            ..Self::default()
        })
    }
    /// Paths are retained after completion, including on provider failure, for review.
    pub fn created_worktrees(&self) -> meh_core::Result<Vec<PathBuf>> {
        self.worktrees
            .lock()
            .map(|w| w.clone())
            .map_err(|_| meh_core::MehError::Config("worktree registry unavailable".into()))
    }
    pub fn run(&self, request: &SubagentRequest) -> meh_core::Result<CompletionResponse> {
        let adapter = self
            .providers
            .get(&request.provider_id)
            .ok_or_else(|| meh_core::MehError::Config("unknown provider".into()))?;
        let model = request
            .model_id
            .clone()
            .or_else(|| adapter.config().default_model.clone())
            .ok_or_else(|| meh_core::MehError::Config("model is required".into()))?;
        let completion = CompletionRequest {
            model,
            system_prompt: Some(format!("Role: {}", request.role)),
            prompt: request.prompt.clone(),
        };
        if !request.isolated_worktree {
            return adapter.complete(completion);
        }
        if !adapter.supports_working_directory() {
            return Err(meh_core::MehError::Config(
                "provider does not support a separate working directory".into(),
            ));
        }
        let path = self.create_worktree()?;
        // The adapter starts in this worktree. This does not sandbox filesystem access.
        adapter.complete_in_directory(completion, &path)
    }
    fn create_worktree(&self) -> meh_core::Result<PathBuf> {
        let cwd = match &self.workspace {
            Some(path) => path.clone(),
            None => std::env::current_dir()?,
        };
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&cwd)
            .output()?;
        if !output.status.success() {
            return Err(meh_core::MehError::Config(
                "worktree isolation requires a Git repository".into(),
            ));
        }
        let root = PathBuf::from(
            String::from_utf8(output.stdout)
                .map_err(|_| {
                    meh_core::MehError::Config("Git returned a non-UTF-8 repository path".into())
                })?
                .trim_end_matches(['\r', '\n']),
        )
        .canonicalize()?;
        let meh = root.join(".meh");
        std::fs::create_dir_all(&meh)?;
        if !meh.canonicalize()?.starts_with(&root) {
            return Err(meh_core::MehError::Config(
                ".meh resolves outside the repository".into(),
            ));
        }
        let directory = meh.join("worktrees");
        std::fs::create_dir_all(&directory)?;
        if !directory.canonicalize()?.starts_with(&root) {
            return Err(meh_core::MehError::Config(
                "worktrees directory resolves outside the repository".into(),
            ));
        }
        let path = directory.join(uuid::Uuid::new_v4().to_string());
        let status = Command::new("git")
            .arg("worktree")
            .arg("add")
            .arg("--detach")
            .arg(&path)
            .arg("HEAD")
            .current_dir(&root)
            .output()?;
        if !status.status.success() {
            return Err(meh_core::MehError::Config(
                "git worktree creation failed; ensure HEAD is committed".into(),
            ));
        }
        self.worktrees
            .lock()
            .map_err(|_| meh_core::MehError::Config("worktree registry unavailable".into()))?
            .push(path.clone());
        Ok(path)
    }
    pub fn parallel(
        &self,
        requests: &[SubagentRequest],
    ) -> Vec<meh_core::Result<CompletionResponse>> {
        std::thread::scope(|scope| {
            requests
                .iter()
                .map(|request| scope.spawn(move || self.run(request)))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| {
                        Err(meh_core::MehError::Config("subagent panicked".into()))
                    })
                })
                .collect()
        })
    }
    pub fn pipeline(
        &self,
        requests: &[SubagentRequest],
    ) -> meh_core::Result<Vec<CompletionResponse>> {
        let mut responses: Vec<CompletionResponse> = Vec::new();
        for request in requests {
            let mut next = request.clone();
            if let Some(previous) = responses.last() {
                next.prompt.push_str("\n\nPrevious stage output:\n");
                next.prompt.push_str(&previous.text);
            }
            responses.push(self.run(&next)?);
        }
        Ok(responses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_core::{
        AuthMethod, ModelInfo, ProviderConfig, ProviderKind, ProviderStatus, TokenUsage,
    };
    struct Mock(ProviderConfig);
    impl ProviderAdapter for Mock {
        fn config(&self) -> &ProviderConfig {
            &self.0
        }
        fn health_check(&self) -> meh_core::Result<ProviderStatus> {
            Ok(ProviderStatus::Ready)
        }
        fn list_models(&self) -> meh_core::Result<Vec<ModelInfo>> {
            Ok(vec![])
        }
        fn complete(&self, req: CompletionRequest) -> meh_core::Result<CompletionResponse> {
            Ok(CompletionResponse {
                text: format!("{}:{}:{}", self.0.id, req.model, req.prompt),
                usage: TokenUsage::default(),
                provider_items: vec![],
                tool_calls: vec![],
            })
        }
    }
    fn mock(id: &str) -> Arc<dyn ProviderAdapter> {
        Arc::new(Mock(ProviderConfig {
            id: id.into(),
            display_name: id.into(),
            kind: ProviderKind::CustomCli,
            enabled: true,
            base_url: None,
            default_model: Some("default".into()),
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        }))
    }
    fn request(id: &str) -> SubagentRequest {
        SubagentRequest {
            role: "test".into(),
            provider_id: id.into(),
            model_id: Some("model".into()),
            prompt: "hello".into(),
            isolated_worktree: false,
        }
    }
    #[cfg(unix)]
    #[test]
    fn worktree_runs_cli_in_separate_checkout_and_preserves_user_changes() {
        let root = std::env::temp_dir().join(format!("meh-worktree-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        fn git(root: &Path, args: &[&str]) {
            let output = Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.invalid"]);
        std::fs::write(root.join("example"), "committed").unwrap();
        git(&root, &["add", "example"]);
        git(&root, &["commit", "-qm", "initial"]);
        std::fs::write(root.join("example"), "uncommitted").unwrap();
        let mut supervisor = SubagentSupervisor::with_workspace(&root).unwrap();
        let config = ProviderConfig {
            id: "cwd".into(),
            display_name: "cwd".into(),
            kind: ProviderKind::CustomCli,
            enabled: true,
            base_url: None,
            default_model: Some("model".into()),
            command: Some("/bin/pwd".into()),
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        };
        supervisor.register(Arc::new(meh_providers::GenericCliAdapter::new(config)));
        let mut req = request("cwd");
        req.isolated_worktree = true;
        let result = supervisor.run(&req).unwrap();
        let paths = supervisor.created_worktrees().unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(
            Path::new(result.text.trim()).canonicalize().unwrap(),
            paths[0].canonicalize().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(paths[0].join("example")).unwrap(),
            "committed"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("example")).unwrap(),
            "uncommitted"
        );
        assert!(paths[0].exists());
        let mut failing_config = supervisor.providers.get("cwd").unwrap().config().clone();
        failing_config.id = "fail".into();
        failing_config.command = Some("/bin/false".into());
        supervisor.register(Arc::new(meh_providers::GenericCliAdapter::new(
            failing_config,
        )));
        let mut failing_request = request("fail");
        failing_request.isolated_worktree = true;
        assert!(supervisor.run(&failing_request).is_err());
        let all_paths = supervisor.created_worktrees().unwrap();
        assert_eq!(all_paths.len(), 2);
        assert!(all_paths[1].exists());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unsupported_provider_does_not_create_worktree() {
        let mut supervisor = SubagentSupervisor::default();
        supervisor.register(mock("mock"));
        let mut req = request("mock");
        req.isolated_worktree = true;
        assert!(supervisor.run(&req).is_err());
        assert!(supervisor.created_worktrees().unwrap().is_empty());
    }
    #[test]
    fn routes_parallel_and_pipeline_to_distinct_providers() {
        let mut supervisor = SubagentSupervisor::default();
        supervisor.register(mock("one"));
        supervisor.register(mock("two"));
        let result = supervisor.parallel(&[request("one"), request("two")]);
        assert_eq!(result[0].as_ref().unwrap().text, "one:model:hello");
        assert_eq!(result[1].as_ref().unwrap().text, "two:model:hello");
        let result = supervisor
            .pipeline(&[request("one"), request("two")])
            .unwrap();
        assert!(result[1].text.contains("one:model:hello"));
    }
}
