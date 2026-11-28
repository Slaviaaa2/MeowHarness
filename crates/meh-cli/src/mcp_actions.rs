//! Explicit opt-in policy and implementation for state-changing MCP calls.
use anyhow::{bail, Context, Result};
use meh_config::AppConfig;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default)]
pub struct Policy {
    pub allow_spawn: bool,
    pub allow_session_send: bool,
}
#[derive(Deserialize)]
struct SpawnArgs {
    task: String,
    provider: Option<String>,
    model: Option<String>,
}
#[derive(Deserialize)]
struct SendArgs {
    session_id: String,
    text: String,
}

pub trait Actions {
    fn spawn(&self, task: &str, provider: Option<&str>, model: Option<&str>) -> Result<Value>;
    fn send(&self, session_id: &str, text: &str) -> Result<Value>;
}
pub fn invoke(policy: Policy, actions: &dyn Actions, name: &str, args: Value) -> Result<Value> {
    match name {
        "meh_spawn_subagent" => {
            if !policy.allow_spawn {
                bail!("operation denied: MCP subagent execution is not enabled");
            }
            let args: SpawnArgs =
                serde_json::from_value(args).context("invalid spawn arguments")?;
            if args.task.trim().is_empty() {
                bail!("task is required");
            }
            actions.spawn(&args.task, args.provider.as_deref(), args.model.as_deref())
        }
        "meh_session_send" => {
            if !policy.allow_session_send {
                bail!("operation denied: MCP session messaging is not enabled");
            }
            let args: SendArgs =
                serde_json::from_value(args).context("invalid session message arguments")?;
            if args.text.trim().is_empty() {
                bail!("message is required");
            }
            uuid::Uuid::parse_str(&args.session_id).context("invalid session ID")?;
            actions.send(&args.session_id, &args.text)
        }
        _ => bail!("unknown MCP operation"),
    }
}
pub struct HostActions {
    pub config: AppConfig,
}
struct AdapterBridge(super::Adapter);
impl meh_providers::ProviderAdapter for AdapterBridge {
    fn config(&self) -> &meh_core::ProviderConfig {
        self.0.adapter().config()
    }
    fn health_check(&self) -> meh_core::Result<meh_core::ProviderStatus> {
        self.0.adapter().health_check()
    }
    fn list_models(&self) -> meh_core::Result<Vec<meh_core::ModelInfo>> {
        self.0.adapter().list_models()
    }
    fn complete(
        &self,
        request: meh_providers::CompletionRequest,
    ) -> meh_core::Result<meh_providers::CompletionResponse> {
        self.0.adapter().complete(request)
    }
}
impl Actions for HostActions {
    fn spawn(&self, task: &str, provider: Option<&str>, model: Option<&str>) -> Result<Value> {
        let id = provider
            .or(self.config.general.default_provider.as_deref())
            .context("provider is required")?;
        let config = self
            .config
            .providers
            .iter()
            .find(|p| p.id == id && p.enabled)
            .context("provider is not enabled")?
            .clone();
        let request = meh_orchestrator::SubagentRequest {
            role: "MCP subagent".into(),
            provider_id: id.to_owned(),
            model_id: model.map(str::to_owned),
            prompt: task.into(),
            isolated_worktree: false,
        };
        // Blocking adapters must run outside the MCP async runtime.
        let response = std::thread::spawn(move || -> Result<_> {
            let mut supervisor = meh_orchestrator::supervisor::SubagentSupervisor::default();
            supervisor.register(Arc::new(AdapterBridge(super::Adapter::new(config)?)));
            Ok(supervisor.run(&request)?)
        })
        .join()
        .map_err(|_| anyhow::anyhow!("subagent worker failed"))??;
        Ok(json!({"text": response.text, "usage": response.usage}))
    }
    fn send(&self, session_id: &str, text: &str) -> Result<Value> {
        send_session(
            &meh_config::global_meh_dir().join("sessions"),
            session_id,
            text,
        )?;
        Ok(json!({"sent": true, "session_id": session_id}))
    }
}

#[cfg(unix)]
fn send_session(dir: &std::path::Path, session_id: &str, text: &str) -> Result<()> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let to_session = uuid::Uuid::parse_str(session_id)?;
    let sent_at_unix = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    meh_orchestrator::ipc::SessionEndpoint::send(
        dir,
        &meh_orchestrator::SessionMessage {
            from_session: uuid::Uuid::new_v4(),
            to_session,
            body: text.into(),
            handoff: None,
            sent_at_unix,
        },
    )?;
    Ok(())
}
#[cfg(not(unix))]
fn send_session(_: &std::path::Path, _: &str, _: &str) -> Result<()> {
    bail!("session IPC is unsupported on this platform")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Mock(AtomicUsize);
    impl Actions for Mock {
        fn spawn(&self, _: &str, _: Option<&str>, _: Option<&str>) -> Result<Value> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"text":"done"}))
        }
        fn send(&self, _: &str, _: &str) -> Result<Value> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"sent":true}))
        }
    }
    #[test]
    fn mutations_require_separate_explicit_grants() {
        let mock = Mock(AtomicUsize::new(0));
        let spawn = json!({"task":"hello"});
        let send = json!({"session_id":uuid::Uuid::new_v4().to_string(),"text":"hello"});
        assert!(invoke(
            Policy::default(),
            &mock,
            "meh_spawn_subagent",
            spawn.clone()
        )
        .is_err());
        assert!(invoke(Policy::default(), &mock, "meh_session_send", send.clone()).is_err());
        let p = Policy {
            allow_spawn: true,
            allow_session_send: false,
        };
        assert_eq!(
            invoke(p, &mock, "meh_spawn_subagent", spawn).unwrap()["text"],
            "done"
        );
        assert!(invoke(p, &mock, "meh_session_send", send.clone()).is_err());
        assert!(invoke(
            Policy {
                allow_spawn: false,
                allow_session_send: true
            },
            &mock,
            "meh_session_send",
            send
        )
        .is_ok());
        assert_eq!(mock.0.load(Ordering::SeqCst), 2);
    }
    #[test]
    fn protocol_host_denies_mutations_by_default() {
        use meh_protocol::mcp::Backend;
        let host = super::super::ProtocolHost::new(AppConfig::default());
        assert!(host
            .invoke("meh_spawn_subagent", json!({"task": "hi"}))
            .is_err());
        assert!(host
            .invoke(
                "meh_session_send",
                json!({"session_id": uuid::Uuid::new_v4().to_string(), "text": "hi"})
            )
            .is_err());
    }
    #[test]
    fn malformed_or_empty_requests_never_invoke_actions() {
        let mock = Mock(AtomicUsize::new(0));
        let policy = Policy {
            allow_spawn: true,
            allow_session_send: true,
        };
        assert!(invoke(policy, &mock, "meh_spawn_subagent", json!({"task":" "})).is_err());
        assert!(invoke(
            policy,
            &mock,
            "meh_session_send",
            json!({"session_id":"bad","text":"hi"})
        )
        .is_err());
        assert_eq!(mock.0.load(Ordering::SeqCst), 0);
    }
    #[cfg(unix)]
    #[test]
    fn session_send_delivers_to_local_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let endpoint = meh_orchestrator::ipc::SessionEndpoint::register(
            dir.path(),
            meh_orchestrator::SessionBeacon {
                session_id: id,
                pid: std::process::id(),
                cwd: std::env::current_dir().unwrap(),
                active_provider: None,
                active_model: None,
                current_goal: None,
                started_at_unix: 0,
            },
        )
        .unwrap();
        send_session(dir.path(), &id.to_string(), "hello").unwrap();
        assert_eq!(endpoint.receive().unwrap().unwrap().body, "hello");
    }
    #[cfg(unix)]
    #[test]
    fn runs_subagent_on_selected_provider() {
        let mut config = AppConfig::default();
        config.providers.push(meh_core::ProviderConfig {
            id: "test".into(),
            display_name: "Test".into(),
            kind: meh_core::ProviderKind::CustomCli,
            enabled: true,
            base_url: None,
            default_model: Some("m".into()),
            command: Some("printf".into()),
            args: vec!["%s".into(), "{{prompt}}".into()],
            auth_method: meh_core::AuthMethod::None,
            reset_ticket_supported: false,
        });
        let result = invoke(
            Policy {
                allow_spawn: true,
                allow_session_send: false,
            },
            &HostActions { config },
            "meh_spawn_subagent",
            json!({"task":"hello", "provider":"test"}),
        )
        .unwrap();
        assert!(result["text"].as_str().unwrap().contains("hello"));
    }
}
