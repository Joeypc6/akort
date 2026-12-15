//! The process-effects worker: single consumer of `lease_revocation` and `kill_process` intents.
// stub until Track A (A5)

use std::sync::Arc;

use crate::daemon::AkortDaemon;
use crate::error::{Rejection, unsupported};
use crate::storage::Tx;

/// Starts the process-effects worker; it exits on daemon shutdown.
pub fn spawn_revocation_worker(daemon: Arc<AkortDaemon>) -> tokio::task::JoinHandle<()> {
    let _ = daemon;
    tokio::spawn(async {})
}

/// Removes a REVOKING lease at `fence` and promotes waiters with their phase and plan node.
pub fn settle_revocation(_tx: &mut Tx, _lease_id: &str, _fence: u64) -> Result<(), Rejection> {
    Err(unsupported())
}
