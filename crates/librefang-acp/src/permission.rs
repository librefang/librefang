//! Bridge from LibreFang `ApprovalRequest` to ACP `session/request_permission`.
//!
//! When a tool needs approval, the kernel fires
//! [`librefang_types::approval::ApprovalEvent::Created`] on the broadcast
//! channel exposed by `ApprovalManager::subscribe()`. This module subscribes,
//! filters by the LibreFang `SessionId` we tracked when our ACP `session/new`
//! ran, and translates each match into a `session/request_permission`
//! request the editor can render in its native modal UI.
//!
//! When the editor user picks an option (or 60s elapses), we feed the
//! decision back via [`AcpKernel::resolve_approval`] so the kernel's
//! [`ApprovalGate`](librefang_types::approval) policy + audit
//! pipeline runs identically to dashboard / TUI / channel approvals.

use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::Client;
use librefang_types::agent::SessionId as LfSessionId;
use librefang_types::approval::{ApprovalDecision, ApprovalEvent, ApprovalRequest};
use tokio::sync::broadcast;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::events::infer_tool_kind;
use crate::session::SessionStore;
use crate::{AcpError, AcpKernel};

/// 60-second client decision timeout. Mirrors hermes-agent's default
/// (see `acp_adapter/permissions.py`) — long enough for a human to
/// read and click, short enough that a hung editor doesn't pin a
/// pending approval indefinitely.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);

/// Run forever (until the connection closes), forwarding kernel
/// `ApprovalEvent::Created` events into `session/request_permission`
/// requests for the matching ACP session.
pub(crate) async fn run_bridge<K: AcpKernel>(
    kernel: Arc<K>,
    sessions: Arc<SessionStore>,
    cx: ConnectionTo<Client>,
) -> Result<(), agent_client_protocol::Error> {
    let mut rx = kernel.subscribe_approvals();
    debug!("ACP permission bridge: subscribed to approval events");
    loop {
        match rx.recv().await {
            Ok(ApprovalEvent::Created(approval)) => {
                // Created fires once per approval; spawn so the ≤60s editor wait never stalls this drain loop.
                let kernel = Arc::clone(&kernel);
                let sessions = Arc::clone(&sessions);
                let cx = cx.clone();
                tokio::spawn(async move {
                    if let Err(e) = dispatch_pending(&kernel, &sessions, &cx, *approval).await {
                        warn!(error = %e, "ACP permission bridge: dispatch_pending failed");
                    }
                });
            }
            // `Resolved` events are emitted as a courtesy to other
            // subscribers (dashboards / TUI). The ACP side has nothing to
            // do — the resolution either came from us (already handled)
            // or from another surface, in which case the editor just
            // never gets to pick.
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(n)) => {
                // Slow consumer. Re-sync via list_pending isn't strictly
                // required because every prompt re-fires Created on tool
                // approval anyway; just log and keep going.
                warn!(
                    skipped = n,
                    "ACP permission bridge: lagged behind broadcast"
                );
            }
            Err(broadcast::error::RecvError::Closed) => {
                debug!("ACP permission bridge: kernel broadcast closed, exiting");
                break;
            }
        }
    }
    Ok(())
}

async fn dispatch_pending<K: AcpKernel>(
    kernel: &Arc<K>,
    sessions: &Arc<SessionStore>,
    cx: &ConnectionTo<Client>,
    approval: ApprovalRequest,
) -> Result<(), AcpError> {
    // Skip approvals not tagged with a session_id — they originated from
    // a non-ACP surface (e.g. a workflow trigger) and have no place to
    // surface in the editor.
    let Some(lf_id_str) = approval.session_id.as_deref() else {
        return Ok(());
    };
    let Ok(lf_uuid) = Uuid::parse_str(lf_id_str) else {
        return Ok(());
    };
    let lf_id = LfSessionId(lf_uuid);

    // Map the LibreFang session id back to its ACP counterpart. If we
    // don't have one, the approval is for a session we don't own —
    // another surface (or a parallel ACP server) will handle it.
    let Some(acp_id) = sessions.find_by_librefang_id(&lf_id) else {
        return Ok(());
    };

    let req_id = approval.id;
    let title = if approval.action_summary.is_empty() {
        approval.tool_name.clone()
    } else {
        format!("{}: {}", approval.tool_name, approval.action_summary)
    };
    // Prefer the LLM-assigned `tool_use_id` so the editor's permission
    // modal attaches to the streaming `ToolCall` card it already
    // rendered (#3313). Fall back to a clearly-namespaced
    // `approval-{req_id}` for paths that don't carry one — the
    // synchronous `KernelHandle::request_approval` blocking path,
    // dashboard-created manual approvals, and pre-existing rows
    // restored from sqlite after a daemon restart.
    let tool_call_id = approval
        .tool_use_id
        .clone()
        .unwrap_or_else(|| format!("approval-{req_id}"));
    let tool_call = ToolCallUpdate::new(
        ToolCallId::new(tool_call_id),
        ToolCallUpdateFields::new()
            .title(title)
            .kind(infer_tool_kind(&approval.tool_name)),
    );
    // Build the permission modal's option set.
    //
    // SECURITY (#3313 review, H2): the in-memory `remembered` cache in
    // `ApprovalManager::remember` is keyed on `(agent_id, tool_name)`
    // *only* — it does NOT bind to args. One click on "Allow always"
    // for `shell_exec` therefore grants the agent a permanent shell
    // key for every future `shell_exec` call regardless of command,
    // which is approximately never what an editor user expects from
    // a per-call permission modal.
    //
    // Until the cache key is widened to include a canonical args
    // hash, suppress `Allow always` for the high-risk tool set so
    // the only way to grant blanket access is via the dashboard /
    // config (where the implications are visible up front).
    // `Deny always` is preserved on every tool — denying forever is
    // safe, only the *allow* side is the foot-gun.
    let high_risk = is_high_risk_tool(&approval.tool_name);
    let mut options = vec![PermissionOption::new(
        "allow_once",
        "Allow once",
        PermissionOptionKind::AllowOnce,
    )];
    if !high_risk {
        options.push(PermissionOption::new(
            "allow_always",
            "Allow always",
            PermissionOptionKind::AllowAlways,
        ));
    }
    options.push(PermissionOption::new(
        "reject_once",
        "Deny",
        PermissionOptionKind::RejectOnce,
    ));
    options.push(PermissionOption::new(
        "reject_always",
        "Deny always",
        PermissionOptionKind::RejectAlways,
    ));

    let perm_req = RequestPermissionRequest::new(acp_id, tool_call, options);
    let sent = cx.send_request(perm_req);

    // Forward the response onto a oneshot we can race against the 60s
    // timeout. The closure registered with `on_receiving_result` runs
    // on the connection's task; sending into a oneshot is cheap.
    let (tx, rx) = tokio::sync::oneshot::channel::<
        Result<RequestPermissionResponse, agent_client_protocol::Error>,
    >();
    sent.on_receiving_result(async move |result| {
        let _ = tx.send(result);
        Ok(())
    })
    .map_err(AcpError::Transport)?;

    let (decision, remember) = match tokio::time::timeout(PERMISSION_TIMEOUT, rx).await {
        Ok(Ok(Ok(resp))) => decision_from_outcome(resp.outcome),
        Ok(Ok(Err(e))) => {
            warn!(error = %e, request_id = %req_id, "ACP request_permission transport error");
            (ApprovalDecision::Denied, false)
        }
        Ok(Err(_recv_err)) => {
            warn!(request_id = %req_id, "ACP request_permission: response channel dropped");
            (ApprovalDecision::Denied, false)
        }
        Err(_elapsed) => {
            debug!(request_id = %req_id, "ACP request_permission timed out, denying");
            (ApprovalDecision::Denied, false)
        }
    };

    // SECURITY (#3313 H2 enforcement): the modal never offers "Allow
    // always" for a high-risk tool, but a misbehaving / compromised ACP
    // client can echo `option_id = "allow_always"` anyway, and
    // `decision_from_outcome` derives `remember` purely from that
    // client-returned id. Re-check here so a persisted `(agent, tool)`
    // *allow* grant can never be installed for a high-risk tool regardless of
    // what the client sends — the suppression lives in the decision path, not
    // only in the option list. A high-risk "Deny always" is still persisted
    // (fail-closed, and offered by the modal unconditionally).
    let remember = sanitize_remember(remember, high_risk, &decision);

    resolve_then_remember(
        kernel,
        req_id,
        &approval.agent_id,
        &approval.tool_name,
        decision,
        remember,
    )
    .await;

    Ok(())
}

/// Apply the one-shot decision before installing any persistent decision.
///
/// A failed resolution leaves the approval pending. Remembering first would
/// nevertheless let later calls bypass that pending approval, so persistence
/// is conditional on the resolution succeeding.
async fn resolve_then_remember<K: AcpKernel>(
    kernel: &Arc<K>,
    request_id: Uuid,
    agent_id: &str,
    tool_name: &str,
    decision: ApprovalDecision,
    remember: bool,
) {
    if let Err(e) = kernel
        .resolve_approval(request_id, decision.clone(), Some("acp".into()))
        .await
    {
        warn!(
            error = %e,
            request_id = %request_id,
            "ACP permission bridge: resolve_approval failed"
        );
        return;
    }

    if remember {
        if let Err(e) = kernel
            .remember_decision(agent_id, tool_name, decision)
            .await
        {
            warn!(
                error = %e,
                request_id = %request_id,
                "ACP permission bridge: remember_decision failed"
            );
        }
    }
}

/// Translate ACP's [`RequestPermissionOutcome`] into LibreFang's
/// [`ApprovalDecision`] plus a `remember_always` flag (#3313).
///
/// * `allow_once` / `reject_once` / `Cancelled` → `(decision, false)` —
///   one-shot, no persistence.
/// * `allow_always` / `reject_always` → `(decision, true)` — caller
///   should also persist via `AcpKernel::remember_decision` so future
///   `(agent_id, tool_name)` calls short-circuit.
fn decision_from_outcome(outcome: RequestPermissionOutcome) -> (ApprovalDecision, bool) {
    match outcome {
        RequestPermissionOutcome::Selected(selected) => {
            let id: &str = &selected.option_id.0;
            match id {
                "allow_once" => (ApprovalDecision::Approved, false),
                "allow_always" => (ApprovalDecision::Approved, true),
                "reject_once" => (ApprovalDecision::Denied, false),
                "reject_always" => (ApprovalDecision::Denied, true),
                _ => {
                    warn!(
                        option_id = id,
                        "ACP permission bridge: unrecognised permission option; denying"
                    );
                    (ApprovalDecision::Denied, false)
                }
            }
        }
        // Cancellation = client wants to abort this turn; deny so the
        // tool execution path bails out cleanly. Don't remember.
        RequestPermissionOutcome::Cancelled => (ApprovalDecision::Denied, false),
        // ACP marks the outcome enum `#[non_exhaustive]`; any future
        // variant defaults to deny without remembering for safety. Log
        // so a schema upgrade doesn't silently downgrade everyone to
        // "Denied" without operators noticing.
        _ => {
            warn!(
                "ACP RequestPermissionOutcome variant not recognised by this build; \
                 denying for safety. Consider upgrading agent-client-protocol."
            );
            (ApprovalDecision::Denied, false)
        }
    }
}

/// Drop a `remember` ("always") flag only for a high-risk **allow**. Called
/// after [`decision_from_outcome`] so an echoed `allow_always` option id from
/// the client can never persist a blanket high-risk grant that the modal
/// deliberately withheld (#3313 H2). A `Denied` decision keeps its flag: the
/// modal offers `reject_always` unconditionally, denying forever is
/// fail-closed, and "Deny always is preserved on every tool" is the documented
/// invariant — so this must gate on the decision, not on `high_risk` alone.
fn sanitize_remember(remember: bool, high_risk: bool, decision: &ApprovalDecision) -> bool {
    if high_risk && matches!(decision, ApprovalDecision::Approved) {
        false
    } else {
        remember
    }
}

/// Tools where a one-click "Allow always" would grant the agent
/// outsized blast radius given the current `(agent, tool_name)`-only
/// cache key in `ApprovalManager::remember` (#3313 review, H2). The
/// permission modal hides `Allow always` for these — operators that
/// genuinely want blanket allow can still set the policy via the
/// dashboard / `agent.toml`, where the scope of what they're doing
/// is visible up front. The low-risk default tool set keeps the
/// "Allow always" UX so casual cases (one approved `file_read` per
/// project) still get the friction reduction.
fn is_high_risk_tool(tool: &str) -> bool {
    matches!(
        tool,
        "shell_exec" | "file_write" | "file_delete" | "apply_patch"
    ) || tool.starts_with("skill_evolve_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{PermissionOptionId, SelectedPermissionOutcome};
    use async_trait::async_trait;
    use librefang_llm_driver::StreamEvent;
    use librefang_types::agent::AgentId;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    fn outcome(id: &'static str) -> RequestPermissionOutcome {
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(PermissionOptionId::new(
            id,
        )))
    }

    #[test]
    fn allow_once_is_approved_no_remember() {
        assert_eq!(
            decision_from_outcome(outcome("allow_once")),
            (ApprovalDecision::Approved, false)
        );
    }

    #[test]
    fn allow_always_is_approved_with_remember() {
        assert_eq!(
            decision_from_outcome(outcome("allow_always")),
            (ApprovalDecision::Approved, true)
        );
    }

    #[test]
    fn reject_once_is_denied_no_remember() {
        assert_eq!(
            decision_from_outcome(outcome("reject_once")),
            (ApprovalDecision::Denied, false)
        );
    }

    #[test]
    fn reject_always_is_denied_with_remember() {
        assert_eq!(
            decision_from_outcome(outcome("reject_always")),
            (ApprovalDecision::Denied, true)
        );
    }

    #[test]
    fn cancelled_is_denied_no_remember() {
        assert_eq!(
            decision_from_outcome(RequestPermissionOutcome::Cancelled),
            (ApprovalDecision::Denied, false)
        );
    }

    #[test]
    fn unknown_id_is_denied_no_remember() {
        for id in ["frobnicate", "allow_bomb", "reject_once_extra"] {
            assert_eq!(
                decision_from_outcome(outcome(id)),
                (ApprovalDecision::Denied, false),
                "unexpected option {id:?} must fail closed"
            );
        }
    }

    struct DecisionKernel {
        calls: Mutex<Vec<&'static str>>,
        approval_tx: broadcast::Sender<ApprovalEvent>,
        fail_resolve: bool,
    }

    impl DecisionKernel {
        fn new(fail_resolve: bool) -> Self {
            let (approval_tx, _) = broadcast::channel(1);
            Self {
                calls: Mutex::new(Vec::new()),
                approval_tx,
                fail_resolve,
            }
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().expect("calls lock").clone()
        }
    }

    #[async_trait]
    impl AcpKernel for DecisionKernel {
        async fn resolve_agent(&self, _name_or_id: &str) -> crate::AcpResult<AgentId> {
            unreachable!("not used by permission decision tests")
        }

        async fn send_prompt(
            &self,
            _agent_id: AgentId,
            _message: String,
            _librefang_session_id: LfSessionId,
        ) -> crate::AcpResult<mpsc::Receiver<StreamEvent>> {
            unreachable!("not used by permission decision tests")
        }

        fn subscribe_approvals(&self) -> broadcast::Receiver<ApprovalEvent> {
            self.approval_tx.subscribe()
        }

        async fn resolve_approval(
            &self,
            _request_id: Uuid,
            _decision: ApprovalDecision,
            _decided_by: Option<String>,
        ) -> crate::AcpResult<()> {
            self.calls.lock().expect("calls lock").push("resolve");
            if self.fail_resolve {
                Err(AcpError::internal("test resolution failure"))
            } else {
                Ok(())
            }
        }

        async fn remember_decision(
            &self,
            _agent_id: &str,
            _tool_name: &str,
            _decision: ApprovalDecision,
        ) -> crate::AcpResult<()> {
            self.calls.lock().expect("calls lock").push("remember");
            Ok(())
        }
    }

    #[tokio::test]
    async fn successful_resolution_precedes_remembering() {
        let kernel = Arc::new(DecisionKernel::new(false));

        resolve_then_remember(
            &kernel,
            Uuid::new_v4(),
            "agent-id",
            "file_read",
            ApprovalDecision::Approved,
            true,
        )
        .await;

        assert_eq!(kernel.calls(), vec!["resolve", "remember"]);
    }

    #[tokio::test]
    async fn failed_resolution_is_not_remembered() {
        let kernel = Arc::new(DecisionKernel::new(true));

        resolve_then_remember(
            &kernel,
            Uuid::new_v4(),
            "agent-id",
            "file_read",
            ApprovalDecision::Approved,
            true,
        )
        .await;

        assert_eq!(kernel.calls(), vec!["resolve"]);
    }

    #[test]
    fn high_risk_allow_always_never_persists_even_if_client_echoes_it() {
        // A compromised / misbehaving ACP client can echo the
        // "allow_always" option id for a high-risk tool even though the
        // modal never offered it. decision_from_outcome trusts the id and
        // returns remember = true; the dispatch path must strip it.
        let (decision, remember) = decision_from_outcome(outcome("allow_always"));
        assert_eq!(decision, ApprovalDecision::Approved);
        assert!(remember, "outcome parser trusts the echoed id");

        let high_risk = is_high_risk_tool("shell_exec");
        assert!(high_risk);
        assert!(
            !sanitize_remember(remember, high_risk, &decision),
            "high-risk allow_always must not persist a grant"
        );
    }

    #[test]
    fn high_risk_deny_always_still_persists() {
        // Regression: "Deny always" is offered on every tool (including
        // high-risk) and denying forever is fail-closed, so a high-risk
        // reject_always MUST persist. Gating suppression on high_risk alone
        // (rather than on Approved) silently dropped this and re-prompted the
        // user on every subsequent high-risk call.
        let (decision, remember) = decision_from_outcome(outcome("reject_always"));
        assert_eq!(decision, ApprovalDecision::Denied);
        assert!(remember, "outcome parser trusts the echoed id");

        let high_risk = is_high_risk_tool("shell_exec");
        assert!(high_risk);
        assert!(
            sanitize_remember(remember, high_risk, &decision),
            "high-risk deny_always must still persist (fail-closed)"
        );
    }

    #[test]
    fn low_risk_allow_always_still_persists() {
        let (decision, remember) = decision_from_outcome(outcome("allow_always"));
        let high_risk = is_high_risk_tool("file_read");
        assert!(!high_risk);
        assert!(
            sanitize_remember(remember, high_risk, &decision),
            "low-risk allow_always keeps the friction-reduction UX"
        );
    }
}
