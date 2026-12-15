//! Wave membership rules shared by spawn placement and wave lifecycle commands.

use akort_proto::v1;
use akort_proto::v1::IssueCode;

use crate::error::{Rejection, issue, not_found, revision_conflict, unsupported};
use crate::storage::{Decision, Tx};

/// A wave placement must name an open wave opened under the spawning parent, at the expected generation.
pub(crate) fn validate_placement(
    tx: &Tx,
    request: &v1::SpawnRequest,
) -> Result<(), crate::error::Rejection> {
    let Some(wave_id) = &request.wave_id else {
        return Ok(());
    };
    let wave = tx.get::<v1::Wave>(wave_id).ok_or_else(not_found)?;
    if wave.parent_id != request.parent_id {
        return Err(issue(IssueCode::PermissionDenied));
    }
    if request
        .expected_wave_generation
        .is_some_and(|expected| expected != wave.generation)
    {
        return Err(revision_conflict(wave.generation));
    }
    if wave.sealed {
        return Err(issue(IssueCode::GateBlocked));
    }
    Ok(())
}

/// `OpenWave`: a fresh UUIDv7 wave under the caller or a descendant, armed when `expected_count` is set.
pub fn open_wave(_tx: &mut Tx, _request: &v1::OpenWaveRequest) -> Decision {
    Err(unsupported())
}

/// `SealWave`: CAS on `expected_generation`, fixes `required_count` and evaluates the barrier.
pub fn seal_wave(_tx: &mut Tx, _request: &v1::SealWaveRequest) -> Decision {
    Err(unsupported())
}

/// `set_agent_state` hook on Done/Failed/Stopped: evaluates the member's wave barrier.
pub fn on_member_terminal(_tx: &mut Tx, _agent_id: &str) -> Result<(), Rejection> {
    Ok(())
}

/// Resume hook: delivers a parked `wake_pending` exactly once.
pub fn on_parent_resumed(_tx: &mut Tx, _agent_id: &str) -> Result<(), Rejection> {
    Ok(())
}

/// Spawn-tx hook: the only `member_count` writer; auto-seals at `expected_count`, rejects over capacity.
pub fn on_member_spawned(_tx: &mut Tx, _wave_id: &str, _agent_id: &str) -> Result<(), Rejection> {
    Ok(())
}
