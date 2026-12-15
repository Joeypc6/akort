//! Doc staleness: one `git diff --name-only` per distinct `last_verified_commit`.
// stub until Track D (D3)

use crate::error::Rejection;
use crate::storage::Tx;

/// Called by verify settlement when `lane_id`'s verified head advances to `head_sha`.
pub fn on_head_advanced(_tx: &mut Tx, _lane_id: &str, _head_sha: &str) -> Result<(), Rejection> {
    Ok(())
}
