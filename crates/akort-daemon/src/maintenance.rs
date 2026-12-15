//! Periodic and boot-time housekeeping: staged GC, verify orphans, docs reconcile, watcher runs.
// stub until Track E (E4)

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tonic::Status;

use crate::daemon::AkortDaemon;
use crate::plan_engine::verify::VerifyConfig;

/// Default `DaemonConfig.maintenance_interval`.
pub const DEFAULT_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(600);

/// One maintenance tick at `now`; tests call it directly.
pub async fn run_maintenance(
    daemon: &AkortDaemon,
    verify: &VerifyConfig,
    now: DateTime<Utc>,
) -> Result<(), Status> {
    crate::staging::gc_staged(daemon, now).await?;
    crate::plan_engine::verify::sweep_orphans(daemon, verify, now).await?;
    crate::docs::reconcile(daemon).await?;
    crate::mission::watchers::recover_stranded(daemon, now).await?;
    crate::mission::waves::retry_parked_inboxes(daemon, now).await?;
    crate::mission::watchers::run_due(daemon, now).await
}

/// Runs once after open, before serving: crash recovery for verify, docs and watchers.
pub async fn boot_pass(daemon: &AkortDaemon, verify: &VerifyConfig) -> Result<(), Status> {
    let now = daemon.now();
    crate::plan_engine::verify::sweep_orphans(daemon, verify, now).await?;
    crate::docs::reconcile(daemon).await?;
    crate::mission::watchers::recover_stranded(daemon, now).await
}

/// Ticks `run_maintenance` every `interval` until daemon shutdown.
pub fn spawn_maintenance(
    daemon: Arc<AkortDaemon>,
    verify: VerifyConfig,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    let _ = (daemon, verify, interval);
    tokio::spawn(async {})
}
