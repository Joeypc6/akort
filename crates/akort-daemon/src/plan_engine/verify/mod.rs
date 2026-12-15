//! Lane verification: queue an attestation for a head SHA and record the host's result.

use std::path::PathBuf;
use std::sync::Arc;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::params;
use tonic::Status;

use super::{live_node, node_target};
use crate::daemon::AkortDaemon;
use crate::error::{Rejection, invalid, issue, not_found};
use crate::storage::{Accepted, Decision, Tx};

mod git;
mod parser;
mod worker;

/// One `git diff --raw -z` record, surfaced before its hunks are scanned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RawEntry {
    /// Raw status letter: A, C, D, M, R, T, U, X.
    pub status: u8,
    pub similarity: Option<u8>,
    pub src_mode: u32,
    pub dst_mode: u32,
    pub src_path: String,
    pub dst_path: String,
}

/// Whole-attempt diffstat persisted into the manifest and attestation (read by `lane_inspect`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DiffCounts {
    pub files: u64,
    pub added: u64,
    pub removed: u64,
}

/// Why a streaming diff attempt stopped; every abort discards all emitted entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifyAbort {
    Status(v1::VerificationEntryStatus),
    /// A raw path failed the FileLock grant check.
    OutOfScope(String),
}

/// Consumer of one attempt's diff stream (C3 implements it; C2 drives it).
pub(crate) trait DiffSink {
    fn on_raw_entry(&mut self, entry: &RawEntry) -> Result<(), VerifyAbort>;
    fn on_added(&mut self, path: &str, bytes: &[u8]);
    fn on_entry(&mut self, entry: v1::VerificationEntry) -> Result<(), VerifyAbort>;
}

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
    tx: &mut Tx,
    lane_id: &str,
    attempt_id: &str,
    passed: bool,
) -> Result<(), Rejection> {
    // stub until C3: the attempt id is the `attestations` receipt ref id `<lane>@<head>`.
    let meta = tx.internal().nodes.get_mut(lane_id).ok_or_else(not_found)?;
    match &mut meta.attestation {
        Some(attestation) if format!("{lane_id}@{}", attestation.head_sha) == attempt_id => {
            attestation.passed = Some(passed);
            let intent_key = format!("verify:{lane_id}:{}", attestation.head_sha);
            tx.sql
                .execute(
                    "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
                    params![intent_key],
                )
                .map_err(|_| issue(IssueCode::Unsupported))?;
            Ok(())
        }
        _ => Err(issue(IssueCode::StaleTurn)),
    }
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
