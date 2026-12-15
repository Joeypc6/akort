//! S1 no-downgrade dialer (T4): follows the operator's route order only, never falls back across kinds.

use super::ConnCtx;
use crate::error::DaemonError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    Direct,
    Tunnel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub kind: RouteKind,
    pub address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialTarget {
    pub env_id: String,
    pub routes: Vec<Route>,
}

pub struct DialedPeer {
    pub ctx: ConnCtx,
    pub channel: tonic::transport::Channel,
}

fn pending(op: &str) -> DaemonError {
    DaemonError::MeshHandshake(format!("mesh dialer {op} not yet implemented"))
}

pub async fn dial(_target: &DialTarget) -> Result<DialedPeer, DaemonError> {
    Err(pending("dial"))
}
