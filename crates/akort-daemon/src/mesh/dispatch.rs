//! B5 · origin dispatch state machine: `DispatchBranch`, cancel, force-fence, `CancelAck`.

use std::sync::Arc;

use super::{ConnCtx, DispatchState};
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

/// Legal origin-side transitions; the writer transaction enforces them.
pub fn can_transition(_from: DispatchState, _to: DispatchState) -> Result<bool, DaemonError> {
    Err(DaemonError::Unsupported("can_transition".into()))
}

pub async fn dispatch_branch(
    _daemon: &Arc<AkortDaemon>,
    _request: v1::DispatchBranchRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("dispatch_branch".into()))
}

pub async fn cancel_dispatch(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::CancelDispatchRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("cancel_dispatch".into()))
}

/// Guards only `promotion_reserved`; moves an active dispatch to `PendingCredentialExpiry` or orphaned.
pub async fn force_fence_dispatch(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::ForceFenceDispatchRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("force_fence_dispatch".into()))
}

pub async fn handle_cancel_ack(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _ack: v1::CancelAck,
) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("handle_cancel_ack".into()))
}
