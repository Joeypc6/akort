//! Watcher cursors, due-run claims and parent notification (D-12 runner on the maintenance tick).
// stub until Track B (B3)

use akort_proto::v1;
use chrono::{DateTime, Utc};
use tonic::Status;

use crate::daemon::AkortDaemon;
use crate::error::{Rejection, unsupported};
use crate::storage::{Decision, Tx};

/// `NotifyWatcherParent`: `woken` → `notified`; tombstoned or stale generations are `STALE_TURN`.
pub fn notify_watcher_parent(_tx: &mut Tx, _request: &v1::NotifyWatcherParentRequest) -> Decision {
    Err(unsupported())
}

/// `set_watcher` hook: ENABLE upserts the cursor; DISABLE/REMOVE bump its generation.
pub fn on_set_watcher(
    _tx: &mut Tx,
    _watcher_id: &str,
    _action: v1::WatcherAction,
) -> Result<(), Rejection> {
    Ok(())
}

/// Expires `woken` runs whose wake settled or whose agent stopped without a notify.
pub async fn recover_stranded(_daemon: &AkortDaemon, _now: DateTime<Utc>) -> Result<(), Status> {
    Ok(())
}

/// Claims due watcher runs and enqueues their wakes, one writer tx per trigger.
pub async fn run_due(_daemon: &AkortDaemon, _now: DateTime<Utc>) -> Result<(), Status> {
    Ok(())
}
