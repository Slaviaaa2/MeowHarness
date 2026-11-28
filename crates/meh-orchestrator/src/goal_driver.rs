//! Persistent, event-driven execution of an autonomous goal checklist.
use crate::{goal_store::GoalStore, tools::ToolEngine, GoalCoordinator};
use meh_core::{GoalPhase, GoalState, MehError, ProviderStatus, Result};
use meh_providers::RecoveryAlert;

/// Progress is persisted after every state change; callers schedule another step
/// or deliver recovery notifications while the goal is paused.
pub struct GoalDriver<'a> {
    pub goal: GoalState,
    store: &'a GoalStore,
    session_id: String,
    eligible: Vec<String>,
    auto_failover: bool,
    auto_resume: bool,
}
impl<'a> GoalDriver<'a> {
    pub fn new(
        goal: GoalState,
        store: &'a GoalStore,
        session_id: impl Into<String>,
        eligible: Vec<String>,
        auto_failover: bool,
        auto_resume: bool,
    ) -> Result<Self> {
        let driver = Self {
            goal,
            store,
            session_id: session_id.into(),
            eligible,
            auto_failover,
            auto_resume,
        };
        driver.persist()?;
        Ok(driver)
    }
    fn persist(&self) -> Result<()> {
        self.store.save(&self.session_id, &self.goal)
    }
    pub fn start(&mut self, provider: &str, now: i64) -> Result<()> {
        if !self.eligible.iter().any(|id| id == provider) {
            return Err(MehError::Config("provider is not eligible for goal".into()));
        }
        GoalCoordinator::start(&mut self.goal, provider.into(), now)
            .map_err(|e| MehError::Config(e.into()))?;
        self.persist()
    }
    /// `execute` must report success only after the checklist item has actually been done.
    pub fn step(
        &mut self,
        statuses: &[(String, ProviderStatus)],
        now: i64,
        mut execute: impl FnMut(&str, &str) -> Result<()>,
    ) -> Result<()> {
        if self.goal.phase != GoalPhase::Executing {
            return Err(MehError::Config("goal is not executing".into()));
        }
        let provider = self
            .goal
            .active_provider_id
            .clone()
            .ok_or_else(|| MehError::Config("goal has no active provider".into()))?;
        let Some(index) = self.goal.items.iter().position(|item| !item.done) else {
            GoalCoordinator::begin_verification(&mut self.goal, now)
                .map_err(|e| MehError::Config(e.into()))?;
            return self.persist();
        };
        match execute(&provider, &self.goal.items[index].title) {
            Ok(()) => {
                self.goal.items[index].done = true;
                self.goal.updated_at_unix = now;
                self.persist()
            }
            Err(MehError::RateLimited { .. }) => {
                let candidates: Vec<_> = statuses
                    .iter()
                    .filter(|(id, _)| self.eligible.contains(id))
                    .cloned()
                    .collect();
                GoalCoordinator::failover(&mut self.goal, &candidates, self.auto_failover, now)
                    .map_err(|e| MehError::Config(e.into()))?;
                self.persist()
            }
            Err(error) => Err(error),
        }
    }
    pub fn recovery(&mut self, alert: &RecoveryAlert, now: i64) -> Result<bool> {
        if !self.auto_resume || !self.eligible.contains(&alert.provider_id) {
            return Ok(false);
        }
        let resumed = GoalCoordinator::on_recovery(&mut self.goal, alert.provider_id.clone(), now);
        if resumed {
            self.persist()?;
        }
        Ok(resumed)
    }
    pub fn verify(&mut self, tools: &ToolEngine, approved: bool, now: i64) -> Result<bool> {
        let output = GoalCoordinator::verify(&mut self.goal, tools, approved, now)?;
        self.persist()?;
        Ok(output.status.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PermissionMode;
    use meh_core::{GoalItem, ResetEvent, ResetEventKind};
    use meh_storage::SqliteHistoryStore;
    #[test]
    #[cfg(unix)]
    fn persists_failover_pause_recovery_and_verification() {
        let root = std::env::temp_dir().join(format!("meh-goal-driver-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let store = GoalStore::new(SqliteHistoryStore::open_in_memory().unwrap(), &root);
        let mut goal = GoalState::new("test", 1);
        goal.items.push(GoalItem {
            title: "work".into(),
            done: false,
        });
        goal.verification_cmd = Some("true".into());
        let mut driver = GoalDriver::new(
            goal,
            &store,
            "session",
            vec!["a".into(), "b".into()],
            true,
            true,
        )
        .unwrap();
        driver.start("a", 2).unwrap();
        let limited = || MehError::RateLimited {
            provider: "a".into(),
            retry_after_secs: None,
            message: "limit".into(),
        };
        driver
            .step(&[("b".into(), ProviderStatus::Ready)], 3, |_, _| {
                Err(limited())
            })
            .unwrap();
        assert_eq!(driver.goal.active_provider_id.as_deref(), Some("b"));
        driver.step(&[], 4, |_, _| Err(limited())).unwrap();
        assert_eq!(
            store.get(driver.goal.id).unwrap().unwrap().phase,
            GoalPhase::RateLimitPaused
        );
        let alert = RecoveryAlert {
            provider_id: "a".into(),
            event: ResetEvent::new("a", ResetEventKind::SpecialDetected, "5h", "recovered", 5),
            unexpected: true,
        };
        assert!(driver.recovery(&alert, 5).unwrap());
        driver
            .step(&[], 6, |provider, item| {
                assert_eq!((provider, item), ("a", "work"));
                Ok(())
            })
            .unwrap();
        driver.step(&[], 7, |_, _| unreachable!()).unwrap();
        let tools = ToolEngine::new(&root, PermissionMode::FullAccess).unwrap();
        assert!(driver.verify(&tools, false, 8).unwrap());
        assert_eq!(
            store.get(driver.goal.id).unwrap().unwrap().phase,
            GoalPhase::Completed
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn inference_429_stays_paused_until_verified_recovery_is_persisted() {
        use meh_core::{AuthMethod, ModelInfo, ProviderConfig, ProviderKind, TokenUsage};
        use meh_providers::{
            usage_service::{Provider, ResetEventSink, UsageService},
            CompletionRequest, CompletionResponse, ProviderAdapter,
        };
        use meh_storage::HistoryStore;
        struct Mock(ProviderConfig);
        impl ProviderAdapter for Mock {
            fn config(&self) -> &ProviderConfig {
                &self.0
            }
            fn health_check(&self) -> Result<ProviderStatus> {
                Ok(ProviderStatus::Ready)
            }
            fn list_models(&self) -> Result<Vec<ModelInfo>> {
                Ok(vec![])
            }
            fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse> {
                Ok(CompletionResponse {
                    text: "ok".into(),
                    usage: TokenUsage::default(),
                    provider_items: vec![],
                    tool_calls: vec![],
                })
            }
        }
        struct Sink(SqliteHistoryStore);
        impl ResetEventSink for Sink {
            fn record(&self, event: &ResetEvent) -> Result<()> {
                self.0.record_reset_event(event.clone())
            }
        }
        let root = std::env::temp_dir().join(format!("meh-goal-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let goal_store = GoalStore::new(SqliteHistoryStore::open_in_memory().unwrap(), &root);
        let mut goal = GoalState::new("task", 1);
        goal.items.push(GoalItem {
            title: "task".into(),
            done: false,
        });
        let mut driver =
            GoalDriver::new(goal, &goal_store, "session", vec!["p".into()], true, true).unwrap();
        driver.start("p", 1).unwrap();
        let mock = Mock(ProviderConfig {
            id: "p".into(),
            display_name: "p".into(),
            kind: ProviderKind::OpenAiCompat,
            enabled: true,
            base_url: None,
            default_model: None,
            command: None,
            args: vec![],
            auth_method: AuthMethod::None,
            reset_ticket_supported: false,
        });
        let sink = Sink(SqliteHistoryStore::open_in_memory().unwrap());
        let mut service = UsageService::new(
            vec![Provider {
                adapter: &mock,
                tracker: None,
            }],
            &sink,
        );
        let (tx, rx) = std::sync::mpsc::channel();
        service.subscribe(tx);
        driver
            .step(&[], 2, |_, _| {
                Err(MehError::RateLimited {
                    provider: "p".into(),
                    retry_after_secs: Some(1),
                    message: "limited".into(),
                })
            })
            .unwrap();
        service.observe_rate_limit("p", Some(1), 2);
        assert!(service.poll(4).unwrap()[0].status.is_rate_limited());
        assert!(rx.try_recv().is_err());
        assert_eq!(
            goal_store.get(driver.goal.id).unwrap().unwrap().phase,
            GoalPhase::RateLimitPaused
        );
        mock.complete(CompletionRequest {
            model: "m".into(),
            system_prompt: None,
            prompt: "Reply OK.".into(),
        })
        .unwrap();
        service.confirm_inference_recovery("p", 5).unwrap();
        assert_eq!(sink.0.list_reset_events(None, None, 10).unwrap().len(), 1);
        assert!(driver.recovery(&rx.try_recv().unwrap(), 5).unwrap());
        assert_eq!(
            goal_store.get(driver.goal.id).unwrap().unwrap().phase,
            GoalPhase::Executing
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
