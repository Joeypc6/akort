//! T6 · S5 gateway and destination reads: challenges, one-shot nonces, cache grants, eviction.

use std::sync::Arc;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

pub async fn issue_read_challenge(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::IssueReadChallengeRequest,
) -> Result<v1::IssueReadChallengeResponse, DaemonError> {
    Err(DaemonError::Unsupported("issue_read_challenge".into()))
}

/// Destination side: consumes the challenge and records the nonce in one writer transaction.
pub async fn verify_read_proof(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _proof: &v1::DeviceReadProof,
    _service_method: &str,
    _request_payload: &[u8],
) -> Result<v1::CacheReadGrant, DaemonError> {
    Err(DaemonError::Unsupported("verify_read_proof".into()))
}

/// Gateway side: every call, hit or miss, needs a `gateway_read_proof` bound to `ConnCtx.binding`.
pub async fn verify_gateway_read_proof(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _proof: &v1::DeviceReadProof,
) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("verify_gateway_read_proof".into()))
}

pub async fn forward_signed_read(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::ForwardSignedReadRequest,
) -> Result<v1::ForwardSignedReadResponse, DaemonError> {
    Err(DaemonError::Unsupported("forward_signed_read".into()))
}
