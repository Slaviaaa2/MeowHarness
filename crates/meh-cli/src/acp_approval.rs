//! Translate ACP permissions to explicit, one-time TUI approval.
use agent_client_protocol::v1::schema::{
    PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome,
};
use meh_core::PermissionDecision;
use meh_providers::acp::PermissionHandler;
use meh_tui::TuiEvent;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    mpsc::{self, Sender},
    Arc,
};

pub const ACP_ASK: u8 = 0;
pub const ACP_ALLOW: u8 = 1;
pub const ACP_DENY: u8 = 2;

pub fn encode_decision(decision: PermissionDecision) -> u8 {
    match decision {
        PermissionDecision::Ask => ACP_ASK,
        PermissionDecision::Allow => ACP_ALLOW,
        PermissionDecision::Deny => ACP_DENY,
    }
}

pub struct TuiPermissionHandler {
    pub tx: Sender<TuiEvent>,
    pub decision: Arc<AtomicU8>,
}

impl TuiPermissionHandler {
    pub fn new(tx: Sender<TuiEvent>, decision: Arc<AtomicU8>) -> Self {
        Self { tx, decision }
    }
}

impl PermissionHandler for TuiPermissionHandler {
    fn decide(&self, request: RequestPermissionRequest) -> RequestPermissionResponse {
        let reject = || {
            request
                .options
                .iter()
                .find(|option| option.kind == PermissionOptionKind::RejectOnce)
                .map(|option| {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        option.option_id.clone(),
                    ))
                })
                .unwrap_or(RequestPermissionOutcome::Cancelled)
        };
        // Never grant persistent authorization through a one-time approval prompt.
        let allow = request
            .options
            .iter()
            .find(|option| option.kind == PermissionOptionKind::AllowOnce);
        let Some(allow) = allow else {
            return RequestPermissionResponse::new(reject());
        };
        match self.decision.load(Ordering::Acquire) {
            ACP_DENY => return RequestPermissionResponse::new(reject()),
            ACP_ALLOW => {
                return RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                    SelectedPermissionOutcome::new(allow.option_id.clone()),
                ));
            }
            _ => {}
        }
        let arguments = match serde_json::to_string_pretty(&request.tool_call) {
            Ok(value) => value,
            Err(_) => return RequestPermissionResponse::new(reject()),
        };
        let name = request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| request.tool_call.fields.name.clone())
            .unwrap_or_else(|| "ACP tool request".into());
        let (reply, rx) = mpsc::channel();
        let approved = self
            .tx
            .send(TuiEvent::ToolApproval {
                name,
                arguments,
                reply,
            })
            .is_ok()
            && rx.recv().unwrap_or(false);
        let outcome = if approved {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                allow.option_id.clone(),
            ))
        } else {
            reject()
        };
        RequestPermissionResponse::new(outcome)
    }
}

/// Routes a nested ACP agent's permission to the currently active outer turn.
/// A turn owns the callback; outside a turn or after disconnect requests are denied.
pub struct SessionPermissionHandler {
    callback: std::sync::Mutex<Option<meh_protocol::acp::ApprovalHandler>>,
    pub plan_mode: bool,
}
impl SessionPermissionHandler {
    pub fn new(plan_mode: bool) -> Self {
        Self {
            callback: std::sync::Mutex::new(None),
            plan_mode,
        }
    }
    pub fn enter(
        &self,
        callback: meh_protocol::acp::ApprovalHandler,
    ) -> anyhow::Result<SessionApprovalGuard<'_>> {
        let mut slot = self
            .callback
            .lock()
            .map_err(|_| anyhow::anyhow!("approval state unavailable"))?;
        if slot.is_some() {
            anyhow::bail!("approval turn already active");
        }
        *slot = Some(callback);
        Ok(SessionApprovalGuard { handler: self })
    }
}
pub struct SessionApprovalGuard<'a> {
    handler: &'a SessionPermissionHandler,
}
impl Drop for SessionApprovalGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.handler.callback.lock() {
            *slot = None;
        }
    }
}
impl PermissionHandler for SessionPermissionHandler {
    fn decide(&self, request: RequestPermissionRequest) -> RequestPermissionResponse {
        let reject = || {
            request
                .options
                .iter()
                .find(|option| option.kind == PermissionOptionKind::RejectOnce)
                .map(|option| {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        option.option_id.clone(),
                    ))
                })
                .unwrap_or(RequestPermissionOutcome::Cancelled)
        };
        let Some(allow) = request
            .options
            .iter()
            .find(|option| option.kind == PermissionOptionKind::AllowOnce)
        else {
            return RequestPermissionResponse::new(reject());
        };
        if self.plan_mode {
            return RequestPermissionResponse::new(reject());
        }
        let callback = self.callback.lock().ok().and_then(|slot| slot.clone());
        let Some(callback) = callback else {
            return RequestPermissionResponse::new(reject());
        };
        let Ok(arguments) = serde_json::to_string_pretty(&request.tool_call) else {
            return RequestPermissionResponse::new(reject());
        };
        let name = request
            .tool_call
            .fields
            .title
            .clone()
            .or_else(|| request.tool_call.fields.name.clone())
            .unwrap_or_else(|| "ACP tool request".into());
        let outcome = if callback(name, arguments) {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                allow.option_id.clone(),
            ))
        } else {
            reject()
        };
        RequestPermissionResponse::new(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{
        PermissionOption, ToolCallUpdate, ToolCallUpdateFields,
    };
    use std::thread;
    fn request(options: Vec<PermissionOption>) -> RequestPermissionRequest {
        RequestPermissionRequest::new(
            "s",
            ToolCallUpdate::new(
                "call",
                ToolCallUpdateFields::new()
                    .title("Run shell")
                    .raw_input(serde_json::json!({"command": "pwd"})),
            ),
            options,
        )
    }
    fn options() -> Vec<PermissionOption> {
        vec![
            PermissionOption::new("yes", "Allow once", PermissionOptionKind::AllowOnce),
            PermissionOption::new("no", "Reject once", PermissionOptionKind::RejectOnce),
        ]
    }
    #[test]
    fn nested_approval_is_scoped_to_current_turn_and_never_grants_persistent_permissions() {
        let handler = SessionPermissionHandler::new(false);
        let denied = RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("no"));
        assert_eq!(handler.decide(request(options())).outcome, denied);
        let guard = handler
            .enter(std::sync::Arc::new(|name, args| {
                assert_eq!(name, "Run shell");
                assert!(args.contains("pwd"));
                true
            }))
            .unwrap();
        assert_eq!(
            handler.decide(request(options())).outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("yes"))
        );
        assert!(handler.enter(std::sync::Arc::new(|_, _| true)).is_err());
        let always = request(vec![PermissionOption::new(
            "always",
            "Always",
            PermissionOptionKind::AllowAlways,
        )]);
        assert_eq!(
            handler.decide(always).outcome,
            RequestPermissionOutcome::Cancelled
        );
        drop(guard);
        assert_eq!(handler.decide(request(options())).outcome, denied);
        let plan = SessionPermissionHandler::new(true);
        let _guard = plan
            .enter(std::sync::Arc::new(|_, _| panic!("plan must not ask")))
            .unwrap();
        assert_eq!(plan.decide(request(options())).outcome, denied);
    }
    #[test]
    fn routes_details_and_one_time_choice() {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            TuiPermissionHandler::new(tx, Arc::new(AtomicU8::new(ACP_ASK)))
                .decide(request(options()))
        });
        match rx.recv().unwrap() {
            TuiEvent::ToolApproval {
                name,
                arguments,
                reply,
            } => {
                assert_eq!(name, "Run shell");
                assert!(arguments.contains("pwd"));
                reply.send(true).unwrap();
            }
            _ => panic!("unexpected event"),
        }
        assert_eq!(
            worker.join().unwrap().outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("yes"))
        );
    }
    #[test]
    fn user_denial_selects_reject_once() {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            TuiPermissionHandler::new(tx, Arc::new(AtomicU8::new(ACP_ASK)))
                .decide(request(options()))
        });
        if let TuiEvent::ToolApproval { reply, .. } = rx.recv().unwrap() {
            reply.send(false).unwrap();
        } else {
            panic!("unexpected event");
        }
        assert_eq!(
            worker.join().unwrap().outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("no"))
        );
    }
    #[test]
    fn plan_decline_and_persistent_only_never_grant() {
        let (tx, rx) = mpsc::channel();
        let plan = TuiPermissionHandler::new(tx.clone(), Arc::new(AtomicU8::new(ACP_DENY)))
            .decide(request(options()));
        assert_eq!(
            plan.outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("no"))
        );
        let auto = TuiPermissionHandler::new(tx.clone(), Arc::new(AtomicU8::new(ACP_ALLOW)))
            .decide(request(options()));
        assert_eq!(
            auto.outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("yes"))
        );
        let forever = request(vec![PermissionOption::new(
            "forever",
            "Allow always",
            PermissionOptionKind::AllowAlways,
        )]);
        assert_eq!(
            TuiPermissionHandler::new(tx.clone(), Arc::new(AtomicU8::new(ACP_ASK)))
                .decide(forever)
                .outcome,
            RequestPermissionOutcome::Cancelled
        );
        assert!(rx.try_recv().is_err());
        drop(rx);
        assert_eq!(
            TuiPermissionHandler::new(tx, Arc::new(AtomicU8::new(ACP_ASK)))
                .decide(request(options()))
                .outcome,
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("no"))
        );
    }
}
