//! B7 · peer-side lane state machine: start, renew, watchdog, `out`/`NoChange`, `CancelAck`.

use std::sync::Arc;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

pub async fn start_remote_lane(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::StartRemoteLaneRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("start_remote_lane".into()))
}

pub async fn renew_dispatch_lease(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::RenewDispatchLeaseRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("renew_dispatch_lease".into()))
}

/// Peer-side cancel: kills the lane's cgroup, waits for exit proof, then emits `CancelAck`.
pub async fn cancel_lane(
    _daemon: &Arc<AkortDaemon>,
    _dispatch_id: &str,
    _dispatch_fence: u64,
) -> Result<v1::CancelAck, DaemonError> {
    Err(DaemonError::Unsupported("cancel_lane".into()))
}
