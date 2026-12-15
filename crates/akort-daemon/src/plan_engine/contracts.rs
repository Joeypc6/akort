//! Published interface contracts and `contract:<name>@>=<v>` required-output checks.
// stub until Track A (A4)

use akort_proto::v1;

use crate::error::unsupported;
use crate::state::DaemonState;
use crate::storage::{Decision, Tx};

/// `PublishContract`: `version == expected_version`, monotonic per `(mission, name)`.
pub fn publish_contract(_tx: &mut Tx, _request: &v1::PublishContractRequest) -> Decision {
    Err(unsupported())
}

/// Gate-core input: one blocker per unmet `contract:<name>@>=<v>` required output of `node_id`.
pub fn required_outputs_blockers(
    _state: &DaemonState,
    _env: &str,
    _node_id: &str,
) -> Vec<v1::Blocker> {
    Vec::new()
}
