//! Thread-safe registry of background subagent runs.
use crate::SubagentRequest;
use meh_core::{SubagentRunInfo, SubagentStatus, TokenUsage};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub struct SubagentTicket {
    pub id: String,
    pub cancel: Arc<AtomicBool>,
}
pub struct SubagentOutcome {
    pub output: String,
    pub usage: TokenUsage,
    pub worktree_path: Option<PathBuf>,
}
pub trait SubagentSpawner: Send + Sync {
    fn spawn(&self, request: SubagentRequest) -> Result<SubagentRunInfo, String>;
    fn list(&self) -> Vec<SubagentRunInfo>;
    fn get(&self, id: &str) -> Option<SubagentRunInfo>;
    fn cancel(&self, id: &str) -> Result<SubagentRunInfo, String>;
}
struct State {
    next: u64,
    max: usize,
    version: u64,
    runs: BTreeMap<u64, (SubagentRunInfo, Arc<AtomicBool>)>,
}
pub struct SubagentRegistry {
    state: Mutex<State>,
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn key(id: &str) -> Option<u64> {
    id.strip_prefix("sa-")?.parse().ok()
}
impl SubagentRegistry {
    pub fn new(max_parallel: usize) -> Self {
        Self {
            state: Mutex::new(State {
                next: 1,
                max: max_parallel.max(1),
                version: 0,
                runs: BTreeMap::new(),
            }),
        }
    }
    pub fn set_max_parallel(&self, max_parallel: usize) {
        let mut s = self.state.lock().unwrap();
        s.max = max_parallel.max(1);
        s.version += 1;
    }
    pub fn begin(
        &self,
        request: &SubagentRequest,
        model_id: &str,
        now_unix: i64,
    ) -> Result<SubagentTicket, String> {
        let mut s = self.state.lock().unwrap();
        if s.runs
            .values()
            .filter(|(r, _)| r.status.is_active())
            .count()
            >= s.max
        {
            return Err("max_parallel_subagents reached".into());
        }
        let n = s.next;
        s.next += 1;
        let id = format!("sa-{n}");
        let cancel = Arc::new(AtomicBool::new(false));
        let info = SubagentRunInfo {
            id: id.clone(),
            role: request.role.clone(),
            provider_id: request.provider_id.clone(),
            model_id: model_id.into(),
            prompt: request.prompt.clone(),
            status: SubagentStatus::Running,
            started_at_unix: now_unix,
            finished_at_unix: None,
            usage: TokenUsage::default(),
            estimated_cost_usd: 0.0,
            output: String::new(),
            worktree_path: None,
        };
        s.runs.insert(n, (info, cancel.clone()));
        s.version += 1;
        Ok(SubagentTicket { id, cancel })
    }
    pub fn finish_ok(
        &self,
        id: &str,
        output: String,
        usage: TokenUsage,
        estimated_cost_usd: f64,
        worktree_path: Option<PathBuf>,
        now: i64,
    ) {
        let mut s = self.state.lock().unwrap();
        if let Some((r, _)) = key(id).and_then(|n| s.runs.get_mut(&n)) {
            if r.status.is_active() {
                r.status = SubagentStatus::Completed;
                r.output = output;
                r.usage = usage;
                r.estimated_cost_usd = estimated_cost_usd;
                r.worktree_path = worktree_path;
                r.finished_at_unix = Some(now);
                s.version += 1;
            }
        }
    }
    pub fn finish_err(&self, id: &str, error: String, now: i64) {
        let mut s = self.state.lock().unwrap();
        if let Some((r, c)) = key(id).and_then(|n| s.runs.get_mut(&n)) {
            if r.status.is_active() {
                r.status = if c.load(Ordering::SeqCst) {
                    SubagentStatus::Cancelled
                } else {
                    SubagentStatus::Failed(error)
                };
                r.finished_at_unix = Some(now);
                s.version += 1;
            }
        }
    }
    pub fn cancel(&self, id: &str) -> Result<SubagentRunInfo, String> {
        let mut s = self.state.lock().unwrap();
        let (r, c) = key(id)
            .and_then(|n| s.runs.get_mut(&n))
            .ok_or("unknown subagent")?;
        if !r.status.is_active() {
            return Err("subagent is not running".into());
        }
        c.store(true, Ordering::SeqCst);
        r.status = SubagentStatus::Cancelled;
        r.finished_at_unix = Some(now());
        let result = r.clone();
        s.version += 1;
        Ok(result)
    }
    pub fn list(&self) -> Vec<SubagentRunInfo> {
        self.state
            .lock()
            .unwrap()
            .runs
            .values()
            .map(|(r, _)| r.clone())
            .collect()
    }
    pub fn get(&self, id: &str) -> Option<SubagentRunInfo> {
        self.state
            .lock()
            .unwrap()
            .runs
            .get(&key(id)?)
            .map(|(r, _)| r.clone())
    }
    pub fn remove_finished(&self, id: &str) -> Result<SubagentRunInfo, String> {
        let mut s = self.state.lock().unwrap();
        let n = key(id).ok_or("unknown subagent")?;
        if s.runs
            .get(&n)
            .ok_or("unknown subagent")?
            .0
            .status
            .is_active()
        {
            return Err("subagent is running".into());
        }
        let r = s.runs.remove(&n).unwrap().0;
        s.version += 1;
        Ok(r)
    }
    pub fn running_count(&self) -> usize {
        self.list().iter().filter(|r| r.status.is_active()).count()
    }
    pub fn cancel_all(&self) {
        for r in self.list() {
            if r.status.is_active() {
                let _ = self.cancel(&r.id);
            }
        }
    }
    pub fn version(&self) -> u64 {
        self.state.lock().unwrap().version
    }
}
pub fn spawn_background(
    registry: Arc<SubagentRegistry>,
    request: SubagentRequest,
    model_id: String,
    run: impl FnOnce(&AtomicBool) -> Result<SubagentOutcome, String> + Send + 'static,
    on_done: impl FnOnce(SubagentRunInfo) + Send + 'static,
) -> Result<SubagentRunInfo, String> {
    let ticket = registry.begin(&request, &model_id, now())?;
    let initial = registry.get(&ticket.id).expect("registered run");
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&ticket.cancel)))
            .unwrap_or_else(|_| Err("subagent panicked".into()));
        match result {
            Ok(outcome) => {
                let cost = meh_core::estimate_cost_usd(&model_id, &outcome.usage);
                registry.finish_ok(
                    &ticket.id,
                    outcome.output,
                    outcome.usage,
                    cost,
                    outcome.worktree_path,
                    now(),
                );
            }
            Err(error) => registry.finish_err(&ticket.id, error, now()),
        };
        if let Some(info) = registry.get(&ticket.id) {
            on_done(info);
        }
    });
    Ok(initial)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> SubagentRequest {
        SubagentRequest {
            role: "worker".into(),
            provider_id: "test".into(),
            model_id: None,
            prompt: "hello".into(),
            isolated_worktree: false,
        }
    }
    #[test]
    fn limit_and_cancel_preserve_state() {
        let registry = SubagentRegistry::new(1);
        let ticket = registry.begin(&request(), "model", 1).unwrap();
        assert_eq!(ticket.id, "sa-1");
        assert!(registry
            .begin(&request(), "model", 1)
            .unwrap_err()
            .contains("max_parallel_subagents"));
        registry.cancel(&ticket.id).unwrap();
        assert!(ticket.cancel.load(Ordering::SeqCst));
        registry.finish_err(&ticket.id, "late".into(), 2);
        assert_eq!(
            registry.get(&ticket.id).unwrap().status,
            SubagentStatus::Cancelled
        );
        assert_eq!(registry.begin(&request(), "model", 3).unwrap().id, "sa-2");
    }
}
