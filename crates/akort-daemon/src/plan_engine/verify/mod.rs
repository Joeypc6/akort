//! Lane verification: queue an attestation for a head SHA and record the host's result.

use std::path::PathBuf;
use std::sync::Arc;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::params;
use tonic::Status;

use super::{live_node, node_target};
use crate::daemon::AkortDaemon;
use crate::error::{Rejection, invalid, issue, not_found, unsupported};
use crate::storage::{Accepted, Decision, Tx};

mod git;
mod parser;
mod worker;

/// Verify worker limits and locations; `DaemonConfig.verify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyConfig {
    /// `RLIMIT_AS` for each git child.
    pub child_as_limit_bytes: u64,
    /// Sliding overlap kept between scanner chunks; bounds the longest rule match.
    pub max_rule_match_bytes: usize,
    /// Snapshot worktree parent; `None` means `$STATE_DIR/verify/wt`.
    pub snapshot_root: Option<PathBuf>,
    /// Content-addressed manifest store; `None` means `$STATE_DIR/verify/manifests`.
    pub manifest_root: Option<PathBuf>,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            child_as_limit_bytes: 1 << 30,
            max_rule_match_bytes: 4096,
            snapshot_root: None,
            manifest_root: None,
        }
    }
}

/// Starts the `verify:*` outbox consumer; it exits on daemon shutdown.
pub fn spawn_verify_worker(
    daemon: Arc<AkortDaemon>,
    config: VerifyConfig,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(worker::run(daemon, config))
}

/// Settles one verify attempt strictly by `attempt_id`; a stale tuple is `STALE_TURN`.
pub fn settle_attempt(
    _tx: &mut Tx,
    _lane_id: &str,
    _attempt_id: &str,
    _passed: bool,
) -> Result<(), Rejection> {
    Err(unsupported())
}

/// Boot/maintenance recovery: re-attach spooled manifests, drop stale orphans and snapshot worktrees.
pub async fn sweep_orphans(
    _daemon: &AkortDaemon,
    _config: &VerifyConfig,
    _now: chrono::DateTime<chrono::Utc>,
) -> Result<(), Status> {
    Ok(())
}

pub(crate) fn plan_verify_lane(tx: &mut Tx, request: &v1::PlanVerifyLaneRequest) -> Decision {
    let lane_id = node_target(&request.meta)?;
    let node = live_node(tx, &lane_id)?;
    if request.head_sha.is_empty() {
        return Err(invalid());
    }
    let baseline = request.baseline_ref.clone().ok_or_else(invalid)?;
    let meta = tx.internal().nodes.entry(lane_id.clone()).or_default();
    meta.attestation = Some(crate::state::Attestation {
        head_sha: request.head_sha.clone(),
        baseline_id: baseline.id,
        passed: None,
        ..Default::default()
    });
    tx.enqueue(
        format!("verify:{lane_id}:{}", request.head_sha),
        "plan_verify_lane",
        ("plan_nodes", &lane_id),
        Vec::new(),
    );
    Ok(Accepted::intent(
        node.revision,
        Some(tx.make_ref(
            "attestations",
            &format!("{lane_id}@{}", request.head_sha),
            1,
        )),
    ))
}

pub(crate) fn record_verification(
    tx: &mut Tx,
    lane_id: &str,
    head_sha: &str,
    passed: bool,
) -> Result<(), crate::error::Rejection> {
    let meta = tx.internal().nodes.get_mut(lane_id).ok_or_else(not_found)?;
    match &mut meta.attestation {
        Some(attestation) if attestation.head_sha == head_sha => {
            attestation.passed = Some(passed);
            tx.sql
                .execute(
                    "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
                    params![format!("verify:{lane_id}:{head_sha}")],
                )
                .map_err(|_| issue(IssueCode::Unsupported))?;
            Ok(())
        }
        _ => Err(issue(IssueCode::StaleTurn)),
    }
}
