//! S1 mesh listener (T4): one listener, ALPN `akort-mesh/1` → Noise IK → h2, live-pin checks, `ConnCtx`.

use std::net::SocketAddr;
use std::sync::Arc;

use super::{DeviceGrant, MeshPeer};
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;

pub const ALPN_MESH: &[u8] = b"akort-mesh/1";
pub const ALPN_H2: &[u8] = b"h2";

#[derive(Debug, Clone)]
pub struct ListenerConfig {
    pub addr: SocketAddr,
    pub tls: bool,
}

/// The remote static after IK; it must resolve to a non-revoked row or the session closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedStatic {
    Peer(MeshPeer),
    Device(Arc<DeviceGrant>),
}

pub trait LivePins: Send + Sync {
    fn resolve(&self, remote_static: &[u8; 32]) -> Option<ResolvedStatic>;
}

fn pending(op: &str) -> DaemonError {
    DaemonError::MeshHandshake(format!("mesh transport {op} not yet implemented"))
}

/// Rejects plaintext on a non-loopback address (`InsecureListener`) before binding.
pub fn check_listener(_config: &ListenerConfig) -> Result<(), DaemonError> {
    Err(pending("check_listener"))
}

/// Accepts connections until shutdown, building one `ConnCtx` per connection.
pub async fn serve(_daemon: Arc<AkortDaemon>, _config: ListenerConfig) -> Result<(), DaemonError> {
    Err(pending("serve"))
}
