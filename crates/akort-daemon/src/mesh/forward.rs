//! T8 · S5 signed command forwarding; gateway-ingress and destination checks stay separate.

use std::sync::Arc;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

/// Gateway filter before relaying byte-for-byte; it grants no authority and never decodes the payload.
pub async fn gateway_ingress_check(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _envelope: &v1::ForwardedCommandEnvelope,
) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("gateway_ingress_check".into()))
}

/// Destination pre-replay guard: pin, cert issuer, signature, payload digest, epoch, fence, expiry.
pub async fn destination_check(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _envelope: &v1::ForwardedCommandEnvelope,
) -> Result<(), DaemonError> {
    Err(DaemonError::Unsupported("destination_check".into()))
}

pub async fn forward_signed_command(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _envelope: v1::ForwardedCommandEnvelope,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("forward_signed_command".into()))
}
