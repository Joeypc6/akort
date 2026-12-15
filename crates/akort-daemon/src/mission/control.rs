//! Agent control RPCs (stages, parent questions, escalation, runtime permissions) and stage nudges.
// stub until Track B (B1)

use akort_proto::v1;

use crate::error::{Rejection, unsupported};
use crate::state::DaemonState;
use crate::storage::{Decision, Tx};

/// `UpdateStage`: records evidence for, or waives, one stage check.
pub fn update_stage(_tx: &mut Tx, _request: &v1::UpdateStageRequest) -> Decision {
    Err(unsupported())
}

/// `AskParent`: an `OwnerRequest` addressed to the caller's parent; never consumes a wave wake.
pub fn ask_parent(_tx: &mut Tx, _request: &v1::AskParentRequest) -> Decision {
    Err(unsupported())
}

/// `Escalate`: re-targets the caller's open request to its grandparent or the Owner.
pub fn escalate(_tx: &mut Tx, _request: &v1::EscalateRequest) -> Decision {
    Err(unsupported())
}

/// `SetPermissions`: writes the runtime mode at AGENT, SUBTREE or MISSION scope.
pub fn set_permissions(_tx: &mut Tx, _request: &v1::SetPermissionsRequest) -> Decision {
    Err(unsupported())
}

/// Own AGENT override → nearest ancestor SUBTREE → mission → `APPROVAL_REQUIRED`.
pub fn effective_runtime_mode(_state: &DaemonState, _agent_id: &str) -> v1::RuntimeMode {
    v1::RuntimeMode::ApprovalRequired
}

/// `turn_boundary` hook: evaluates required stage checks after the settle write.
pub fn on_turn_end(_tx: &mut Tx, _agent_id: &str) -> Result<(), Rejection> {
    Ok(())
}

/// Enqueues the one-per-stage/turn nudge for unmet required checks; true when a new nudge was written.
pub fn nudge_unmet(_tx: &mut Tx, _agent_id: &str) -> Result<bool, Rejection> {
    Ok(false)
}

/// Completion stage gate: Ok(true) = nudge just committed (non-completion), Ok(false) = nothing unmet, Err = blocked.
// replaced by Track B at merge
pub fn completion_gate(_tx: &mut Tx, _agent_id: &str) -> Result<bool, Rejection> {
    Ok(false)
}

pub const STAGE_CHECK_UNMET: &str = "stage_check_unmet";

/// One blocker per unmet required check of the agent's stage: `reason_code = STAGE_CHECK_UNMET`, `blocked` = agent, `blocking` = stage check.
// replaced by Track B at merge
pub fn stage_blockers(_state: &DaemonState, _env: &str, _agent_id: &str) -> Vec<v1::Blocker> {
    Vec::new()
}

/// Marks satisfied stage checks bound to `node_id` unsatisfied after its evidence changed.
pub fn reopen_checks_for(_tx: &mut Tx, _node_id: &str) -> Result<(), Rejection> {
    Ok(())
}
