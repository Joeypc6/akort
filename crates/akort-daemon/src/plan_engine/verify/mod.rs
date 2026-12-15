//! Lane verification: queue an attestation for a head SHA and record the host's result.

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::params;

use super::{live_node, node_target};
use crate::error::{invalid, issue, not_found};
use crate::storage::{Accepted, Decision, Tx};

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
