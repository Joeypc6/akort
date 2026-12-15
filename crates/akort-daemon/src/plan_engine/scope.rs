//! Lead scope ledgers (`scope_ledgers`): objective, boundaries and completion criteria per lead.
// stub until Track D (D1)

use akort_proto::v1;
use rusqlite::Connection;

use crate::error::{DaemonError, unsupported};
use crate::storage::{Decision, Tx};

/// `GetScope`: the ledger addressed by `target` (`mission_id` + `agent_id`).
pub fn get_scope(_sql: &Connection, _target: &v1::Target) -> Result<v1::LeadScope, DaemonError> {
    Err(unsupported().into())
}

/// `UpdateScope`: CAS on `expected_revision`; only the ledger's lead, its coordinator or Owner write.
pub fn update_scope(_tx: &mut Tx, _request: &v1::UpdateScopeRequest) -> Decision {
    Err(unsupported())
}

/// `CheckScopeCriteria`: criteria of the addressed ledger partitioned by state.
pub fn check_scope_criteria(
    _sql: &Connection,
    _target: &v1::Target,
) -> Result<v1::ScopeCriteriaReport, DaemonError> {
    Err(unsupported().into())
}

/// Gate-core input: `scope_criteria_open` blockers for a node bound to a ledger with OPEN criteria.
pub fn completion_gate(
    _state: &crate::state::DaemonState,
    _sql: &Connection,
    _env: &str,
    _node_id: &str,
) -> Result<Vec<v1::Blocker>, DaemonError> {
    Ok(Vec::new())
}

/// Spawn-brief header (≤ 300 tokens of non_goals/invariants/locked_decisions) inherited from `parent_agent_id`.
pub fn inheritance_header(
    _sql: &Connection,
    _parent_agent_id: &str,
) -> Result<Option<String>, DaemonError> {
    Ok(None)
}
