//! B3 · S6 op W and the bundle wire: ref negotiation, WIP bundle creation, 64 KiB chunk streaming.

use std::path::PathBuf;
use std::sync::Arc;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

pub const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WipBundle {
    pub path: PathBuf,
    pub manifest: v1::BundleManifest,
}

pub async fn negotiate_bundle_refs(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::NegotiateBundleRefsRequest,
) -> Result<v1::NegotiateBundleRefsResponse, DaemonError> {
    Err(DaemonError::Unsupported("negotiate_bundle_refs".into()))
}

pub async fn create_wip_bundle(
    _daemon: &Arc<AkortDaemon>,
    _dispatch_id: &str,
    _negotiated: &v1::NegotiateBundleRefsResponse,
) -> Result<WipBundle, DaemonError> {
    Err(DaemonError::Unsupported("create_wip_bundle".into()))
}

pub async fn stream_git_bundle(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _chunks: tonic::Streaming<v1::BundleChunk>,
) -> Result<v1::BundleReceipt, DaemonError> {
    Err(DaemonError::Unsupported("stream_git_bundle".into()))
}

pub async fn return_lane_bundle(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _chunks: tonic::Streaming<v1::BundleChunk>,
) -> Result<v1::BundleReceipt, DaemonError> {
    Err(DaemonError::Unsupported("return_lane_bundle".into()))
}
