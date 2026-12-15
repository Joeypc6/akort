//! T10 · Mode 2 coordination tunnel: on/off with zero egress when off, IK demux, S4 v2 enrollment.

use std::sync::Arc;

use crate::daemon::AkortDaemon;
use crate::error::DaemonError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordConfig {
    pub coordination_url: String,
    pub enabled: bool,
}

/// Mode 2 on/off switch; when off the daemon opens no coordination socket at all.
pub async fn set_enabled(
    _daemon: &Arc<AkortDaemon>,
    _config: CoordConfig,
) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("set_enabled".into()))
}

/// Re-posts operator-signer enrollments (fresh nonce) after a new `relay_instance_id` welcome.
pub async fn enroll_signers(_daemon: &Arc<AkortDaemon>) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("enroll_signers".into()))
}

/// Verifies and applies v2 revocations in one writer transaction (`ns`, env, operator pin, `issued_at`).
pub async fn fetch_revocations(
    _daemon: &Arc<AkortDaemon>,
    _since_ms: i64,
) -> Result<usize, DaemonError> {
    Err(DaemonError::Unsupported("fetch_revocations".into()))
}
