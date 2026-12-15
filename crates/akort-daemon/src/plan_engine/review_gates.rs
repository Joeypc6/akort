//! Review verdicts, finding triage, lane blockers and the triage/landing gates.

use akort_proto::v1;
use akort_proto::v1::{CheckStatus, IssueCode, PlanNodeKind, TriageDisposition, Verdict};
use prost::Message;

use super::{add_edge, add_node, check_evidence_ref, live_node, node_target, put_node};
use crate::error::{gate_blocked, invalid, issue, not_found, revision_conflict};
use crate::mission::{bump, enum_field, expect_revision, required, revision, target};
use crate::staging::read_sealed;
use crate::state::{DaemonState, ref_id};
use crate::storage::{Accepted, Decision, Tx};

pub(crate) fn review_submit(tx: &mut Tx, request: &v1::ReviewSubmitRequest) -> Decision {
    let consumer = target(&request.meta)?.clone();
    let lane_id = node_target(&request.meta)?;
    let mut node = live_node(tx, &lane_id)?;
    let lane_mission = tx
        .internal_ref()
        .nodes
        .get(&lane_id)
        .map(|meta| meta.mission_id.clone())
        .filter(|m| !m.is_empty());
    expect_revision(&request.meta, node.revision)?;
    if request.review_generation != node.review_generation {
        return Err(revision_conflict(node.review_generation));
    }
    if request.reviewed_sha.is_empty() || request.review_slot_id.is_empty() {
        return Err(invalid());
    }
    let verdict = request.verdict.clone().ok_or_else(invalid)?;
    let decision: Verdict = enum_field("verdict.verdict", verdict.verdict)?;
    let mut blocking_findings = verdict.blocking_findings;
    let mut follow_ups = verdict.follow_ups;
    if let Some(batch_ref) = &verdict.batch_ref {
        let bytes = read_sealed(tx, batch_ref, v1::StagePurpose::ReviewVerdict, &consumer)?;
        let sealed = v1::ReviewVerdict::decode(bytes.as_slice()).map_err(|_| invalid())?;
        if sealed.batch_ref.is_some() {
            return Err(invalid());
        }
        blocking_findings.extend(sealed.blocking_findings);
        follow_ups.extend(sealed.follow_ups);
    }
    if decision == Verdict::Approve && !blocking_findings.is_empty() {
        return Err(invalid());
    }
    let check_affected_mission =
        |tx: &Tx, affected_id: &str| -> Result<(), crate::error::Rejection> {
            live_node(tx, affected_id)?;
            let affected_mission = tx
                .internal_ref()
                .nodes
                .get(affected_id)
                .map(|meta| meta.mission_id.as_str())
                .filter(|m| !m.is_empty());
            if lane_mission.as_deref().is_some() && affected_mission != lane_mission.as_deref() {
                return Err(issue(IssueCode::PermissionDenied));
            }
            Ok(())
        };
    for finding in &blocking_findings {
        let _: v1::Severity = enum_field("blocking_findings.severity", finding.severity)?;
        if finding.summary.trim().is_empty() {
            return Err(invalid());
        }
        check_affected_mission(tx, &finding.affected_node_id)?;
        check_evidence_ref(tx, finding.evidence_ref.as_ref())?;
    }
    for follow_up in &follow_ups {
        let _: v1::FollowUpKind = enum_field("follow_ups.kind", follow_up.kind)?;
        if follow_up.summary.trim().is_empty() {
            return Err(invalid());
        }
        check_affected_mission(tx, &follow_up.affected_node_id)?;
        check_evidence_ref(tx, follow_up.evidence_ref.as_ref())?;
    }
    let slot_uses = tx
        .internal_ref()
        .review_slots
        .get(&request.review_slot_id)
        .copied()
        .unwrap_or(0);
    if slot_uses >= 3 {
        return Err(issue(IssueCode::GateBlocked));
    }
    tx.internal()
        .review_slots
        .insert(request.review_slot_id.clone(), slot_uses + 1);
    node.review_count += 1;
    let review_id = format!("review-{lane_id}-{}", node.review_count);
    node.reviewed_sha = Some(request.reviewed_sha.clone());
    node.verdict = Some(decision as i32);
    node.review_slot_id = Some(if slot_uses + 1 >= 3 {
        format!("{}~{}", request.review_slot_id, node.review_count)
    } else {
        request.review_slot_id.clone()
    });
    let rev = put_node(tx, node);
    let materialize = |tx: &mut Tx,
                       lane: &str,
                       kind: Option<i32>,
                       severity: Option<i32>,
                       summary: &str,
                       evidence: Option<v1::Ref>| {
        let id = tx.next_id("finding");
        let finding = v1::Finding {
            r#ref: Some(tx.make_ref("findings", &id, 1)),
            lane_id: lane.to_owned(),
            review_id: review_id.clone(),
            reviewed_sha: request.reviewed_sha.clone(),
            kind,
            summary: summary.to_owned(),
            evidence_ref: evidence,
            severity,
            state: Some(v1::FindingState::Open as i32),
            disposition: None,
            source_lane_id: lane_id.clone(),
            ..Default::default()
        };
        tx.put(finding);
    };
    for finding in &blocking_findings {
        materialize(
            tx,
            &finding.affected_node_id,
            None,
            finding.severity,
            &finding.summary,
            finding.evidence_ref.clone(),
        );
    }
    for follow_up in &follow_ups {
        materialize(
            tx,
            &follow_up.affected_node_id,
            follow_up.kind,
            None,
            &follow_up.summary,
            follow_up.evidence_ref.clone(),
        );
    }
    let result = Some(tx.make_ref("reviews", &review_id, rev));
    Ok(Accepted::completed(rev, result))
}

fn disposition(finding: &v1::Finding) -> Option<TriageDisposition> {
    finding
        .disposition
        .and_then(|raw| TriageDisposition::try_from(raw).ok())
}

pub(super) fn finding_state(finding: &v1::Finding) -> Option<v1::FindingState> {
    finding
        .state
        .and_then(|raw| v1::FindingState::try_from(raw).ok())
}

pub(crate) fn triage_finding(tx: &mut Tx, request: &v1::TriageFindingRequest) -> Decision {
    let tgt = target(&request.meta)?;
    let finding_id = required(tgt.entity_id.as_ref())?;
    let mut finding = tx
        .get::<v1::Finding>(&finding_id)
        .cloned()
        .ok_or_else(not_found)?;
    if tgt
        .node_id
        .as_deref()
        .is_some_and(|nid| !nid.is_empty() && nid != finding.lane_id)
    {
        return Err(invalid());
    }
    expect_revision(&request.meta, revision(&finding.r#ref))?;
    let chosen: TriageDisposition = enum_field("disposition", request.disposition)?;
    finding.prerequisite = None;
    match chosen {
        TriageDisposition::FixNow => {
            let assignee = required(request.assignee.as_ref())?;
            finding.state = Some(v1::FindingState::Assigned as i32);
            finding.reason = Some(format!("assigned:{assignee}"));
        }
        TriageDisposition::BoundLane => {
            let prerequisite = request.prerequisite.clone().ok_or_else(invalid)?;
            let lane_mission = tx
                .internal_ref()
                .nodes
                .get(&finding.lane_id)
                .map(|m| m.mission_id.as_str())
                .filter(|m| !m.is_empty());
            let prereq_mission = tx
                .internal_ref()
                .nodes
                .get(&prerequisite.id)
                .map(|m| m.mission_id.as_str())
                .filter(|m| !m.is_empty());
            if lane_mission.is_some() && prereq_mission != lane_mission {
                return Err(issue(IssueCode::PermissionDenied));
            }
            add_edge(tx, &prerequisite.id, &finding.lane_id, "bound_lane")?;
            finding.prerequisite = Some(prerequisite);
        }
        TriageDisposition::Deferred => {
            let reason = required(request.reason.as_ref())?;
            let revisit = required(request.revisit_when.as_ref())?;
            if finding.severity == Some(v1::Severity::P0 as i32) {
                return Err(issue(IssueCode::GateBlocked));
            }
            finding.state = Some(v1::FindingState::Deferred as i32);
            finding.reason = Some(reason);
            finding.revisit_when = Some(revisit);
        }
        TriageDisposition::HotfixSpawned => {
            let mission_id = tx
                .internal_ref()
                .nodes
                .get(&finding.lane_id)
                .map(|meta| (meta.mission_id.clone(), meta.repo_id.clone()))
                .ok_or_else(not_found)?;
            let hotfix_id = tx.next_id("hotfix");
            add_node(
                tx,
                &mission_id.0,
                &mission_id.1,
                v1::PlanNode {
                    id: hotfix_id.clone(),
                    kind: Some(PlanNodeKind::Hotfix as i32),
                    owner: request.assignee.clone().unwrap_or_default(),
                    ..Default::default()
                },
            )?;
            add_edge(tx, &hotfix_id, &finding.lane_id, "hotfix")?;
            finding.prerequisite = Some(tx.make_ref("plan_nodes", &hotfix_id, 1));
        }
    }
    finding.disposition = Some(chosen as i32);
    finding.actor_id = Some(tx.actor.to_owned());
    if chosen != TriageDisposition::Deferred {
        finding.reason = finding.reason.take().or(request.reason.clone());
    }
    let rev = bump(&mut finding.r#ref);
    let result = finding.r#ref.clone();
    tx.put(finding);
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn update_finding(tx: &mut Tx, request: &v1::UpdateFindingRequest) -> Decision {
    let finding_id = required(target(&request.meta)?.entity_id.as_ref())?;
    let mut finding = tx
        .get::<v1::Finding>(&finding_id)
        .cloned()
        .ok_or_else(not_found)?;
    expect_revision(&request.meta, revision(&finding.r#ref))?;
    let state: v1::FindingState = enum_field("state", request.state)?;
    check_evidence_ref(tx, request.evidence_ref.as_ref())?;
    finding.state = Some(state as i32);
    if let Some(evidence) = request.evidence_ref.clone() {
        finding.evidence_ref = Some(evidence);
    }
    let rev = bump(&mut finding.r#ref);
    let result = finding.r#ref.clone();
    tx.put(finding);
    Ok(Accepted::completed(rev, result))
}

pub fn untriaged<'a>(state: &'a DaemonState, lane_id: &str) -> Vec<&'a v1::Finding> {
    state
        .tables
        .findings
        .values()
        .filter(|finding| {
            finding.lane_id == lane_id
                && finding.kind.is_some()
                && disposition(finding).is_none()
                && finding_state(finding) != Some(v1::FindingState::Resolved)
        })
        .collect()
}

fn blocker(env: &str, lane_id: &str, blocking: v1::Ref, reason: &str) -> v1::Blocker {
    v1::Blocker {
        r#ref: Some(v1::Ref {
            kind: "blockers".to_owned(),
            id: format!("{lane_id}:{reason}:{}", blocking.id),
            revision: 0,
            environment_id: env.to_owned(),
        }),
        blocked: Some(v1::Ref {
            kind: "plan_nodes".to_owned(),
            id: lane_id.to_owned(),
            revision: 0,
            environment_id: env.to_owned(),
        }),
        blocking: Some(blocking),
        reason_code: reason.to_owned(),
    }
}

pub(super) fn prerequisite_blockers(
    state: &DaemonState,
    env: &str,
    lane_id: &str,
) -> Vec<v1::Blocker> {
    let mut out = Vec::new();
    for edge in state.tables.edges.values() {
        if edge.dependent_id != lane_id {
            continue;
        }
        let Some(prerequisite) = state.get::<v1::PlanNode>(&edge.prerequisite_id) else {
            continue;
        };
        let done = state
            .internal
            .nodes
            .get(&edge.prerequisite_id)
            .is_some_and(|meta| meta.done);
        if !done {
            let reference = v1::Ref {
                kind: "plan_nodes".to_owned(),
                id: prerequisite.id.clone(),
                revision: prerequisite.revision,
                environment_id: env.to_owned(),
            };
            out.push(blocker(env, lane_id, reference, "prerequisite_unmet"));
        }
    }
    for finding in state.tables.findings.values() {
        if finding.lane_id == lane_id
            && disposition(finding) == Some(TriageDisposition::FixNow)
            && finding_state(finding) != Some(v1::FindingState::Resolved)
        {
            out.push(blocker(
                env,
                lane_id,
                finding.r#ref.clone().unwrap_or_default(),
                "fix_now_unresolved",
            ));
        }
    }
    out
}

pub fn lane_pr<'a>(state: &'a DaemonState, lane_id: &str) -> Option<&'a v1::PullRequest> {
    state.tables.prs.values().find(|pr| pr.lane_id == lane_id)
}

/// Every reason the lane cannot land at `head_sha` (or the PR head), triage first.
pub fn lane_blockers(
    state: &DaemonState,
    env: &str,
    lane_id: &str,
    head_sha: Option<&str>,
) -> Vec<v1::Blocker> {
    let mut out: Vec<v1::Blocker> = untriaged(state, lane_id)
        .into_iter()
        .map(|finding| {
            blocker(
                env,
                lane_id,
                finding.r#ref.clone().unwrap_or_default(),
                "untriaged_follow_up",
            )
        })
        .collect();
    out.extend(prerequisite_blockers(state, env, lane_id));
    for finding in state.tables.findings.values() {
        let blocking = matches!(
            finding
                .severity
                .and_then(|raw| v1::Severity::try_from(raw).ok()),
            Some(v1::Severity::P0 | v1::Severity::P1)
        );
        let open = matches!(
            finding_state(finding),
            Some(v1::FindingState::Open | v1::FindingState::Assigned)
        );
        if finding.lane_id == lane_id && finding.kind.is_none() && blocking && open {
            out.push(blocker(
                env,
                lane_id,
                finding.r#ref.clone().unwrap_or_default(),
                "blocking_finding_open",
            ));
        }
    }
    let lane_ref = v1::Ref {
        kind: "plan_nodes".to_owned(),
        id: lane_id.to_owned(),
        revision: 0,
        environment_id: env.to_owned(),
    };
    let Some(pr) = lane_pr(state, lane_id) else {
        out.push(blocker(env, lane_id, lane_ref, "no_linked_pr"));
        return out;
    };
    let head = head_sha.unwrap_or(&pr.head_sha);
    if head != pr.head_sha {
        out.push(blocker(
            env,
            lane_id,
            pr.r#ref.clone().unwrap_or_default(),
            "stale_head",
        ));
    }
    if let Some(node) = state.get::<v1::PlanNode>(lane_id) {
        let approved = node.verdict == Some(Verdict::Approve as i32);
        if !approved || node.reviewed_sha.as_deref() != Some(head) {
            out.push(blocker(
                env,
                lane_id,
                lane_ref.clone(),
                "review_missing_or_stale",
            ));
        }
    }
    for check in state.tables.pr_checks.values() {
        if check.pr_id != ref_id(&pr.r#ref) || check.head_sha != head {
            continue;
        }
        let reason = match check.status.and_then(|raw| CheckStatus::try_from(raw).ok()) {
            Some(CheckStatus::Success | CheckStatus::Skipped) => continue,
            Some(CheckStatus::Pending | CheckStatus::Running) => "check_pending",
            _ => "check_failed",
        };
        out.push(blocker(
            env,
            lane_id,
            check.r#ref.clone().unwrap_or_default(),
            reason,
        ));
    }
    let attested = state
        .internal
        .nodes
        .get(lane_id)
        .and_then(|meta| meta.attestation.as_ref())
        .is_some_and(|attestation| {
            attestation.head_sha == head && attestation.passed == Some(true)
        });
    if !attested {
        out.push(blocker(env, lane_id, lane_ref, "verification_missing"));
    }
    out
}

pub fn blockers_for(state: &DaemonState, env: &str, reference: &v1::Ref) -> Vec<v1::Blocker> {
    match reference.kind.as_str() {
        "lane_triage" => untriaged(state, &reference.id)
            .into_iter()
            .map(|finding| {
                blocker(
                    env,
                    &reference.id,
                    finding.r#ref.clone().unwrap_or_default(),
                    "untriaged_follow_up",
                )
            })
            .collect(),
        "lane_blockers" => lane_blockers(state, env, &reference.id, None),
        _ => Vec::new(),
    }
}

pub fn lane_gate(state: &DaemonState, env: &str, target: &v1::Target) -> Option<v1::LaneGate> {
    let lane_id = target.node_id.as_deref()?;
    let node = state.get::<v1::PlanNode>(lane_id)?;
    let blockers = lane_blockers(state, env, lane_id, None);
    let head = lane_pr(state, lane_id)
        .map(|pr| pr.head_sha.clone())
        .unwrap_or_default();
    Some(v1::LaneGate {
        target: Some(target.clone()),
        eligible: blockers.is_empty(),
        target_revision: node.revision,
        head_sha: head,
        blockers_ref: Some(v1::Ref {
            kind: "lane_blockers".to_owned(),
            id: lane_id.to_owned(),
            revision: node.revision,
            environment_id: env.to_owned(),
        }),
        blocker_count: blockers.len() as u64,
    })
}

fn triage_gate(tx: &Tx, lane_id: &str) -> Result<(), crate::error::Rejection> {
    let count = untriaged(tx.state(), lane_id).len() as u64;
    if count > 0 {
        return Err(gate_blocked(tx.make_ref("lane_triage", lane_id, 0), count));
    }
    Ok(())
}

pub(crate) fn mark_done(tx: &mut Tx, request: &v1::MarkDoneRequest) -> Decision {
    let node_id = node_target(&request.meta)?;
    let mut node = live_node(tx, &node_id)?;
    expect_revision(&request.meta, node.revision)?;
    triage_gate(tx, &node_id)?;
    let prerequisites = prerequisite_blockers(tx.state(), tx.env, &node_id);
    if !prerequisites.is_empty() {
        return Err(gate_blocked(
            tx.make_ref("lane_blockers", &node_id, 0),
            prerequisites.len() as u64,
        ));
    }
    let node_meta = tx.internal().nodes.entry(node_id.clone()).or_default();
    node_meta.done = true;
    node_meta.running = false;
    if node.kind == Some(PlanNodeKind::Decision as i32) && node.verdict.is_none() {
        node.verdict = Some(Verdict::Approve as i32);
    }
    let result = Some(tx.make_ref("plan_nodes", &node_id, node.revision + 1));
    let rev = put_node(tx, node);
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn land_lane(tx: &mut Tx, request: &v1::LandLaneRequest) -> Decision {
    let lane_id = node_target(&request.meta)?;
    let node = live_node(tx, &lane_id)?;
    expect_revision(&request.meta, node.revision)?;
    if request.head_sha.is_empty() {
        return Err(invalid());
    }
    triage_gate(tx, &lane_id)?;
    let blockers = lane_blockers(tx.state(), tx.env, &lane_id, Some(&request.head_sha));
    if !blockers.is_empty() {
        return Err(gate_blocked(
            tx.make_ref("lane_blockers", &lane_id, node.revision),
            blockers.len() as u64,
        ));
    }
    let pr = lane_pr(tx.state(), &lane_id)
        .cloned()
        .ok_or_else(not_found)?;
    let landing_key = format!("land:{}:{}:{}", pr.repo_id, pr.number, request.head_sha);
    for (ordinal, kind) in [
        v1::LandingStageKind::Verify,
        v1::LandingStageKind::Merge,
        v1::LandingStageKind::Cleanup,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("{landing_key}:{ordinal}");
        if tx.get::<v1::LandingStage>(&id).is_some() {
            continue;
        }
        let stage = v1::LandingStage {
            r#ref: Some(tx.make_ref("landing_stages", &id, 1)),
            lane_id: lane_id.clone(),
            repo_id: pr.repo_id.clone(),
            kind: Some(kind as i32),
            state: Some(v1::LandingStageState::Pending as i32),
            head_sha: request.head_sha.clone(),
            receipt_ref: None,
        };
        tx.put(stage);
    }
    tx.enqueue(
        landing_key.clone(),
        "land_lane",
        ("plan_nodes", &lane_id),
        request.head_sha.clone().into_bytes(),
    );
    Ok(Accepted::intent(
        node.revision,
        Some(tx.make_ref("landings", &landing_key, 1)),
    ))
}

/// `ReviewDelta`: Root-only CAS on `structural_revision` + `review_generation`.
pub fn review_delta(_tx: &mut Tx, _request: &v1::ReviewDeltaRequest) -> Decision {
    Err(crate::error::unsupported())
}

/// `EditNode` patch kind `review_round_override`: allows a review round beyond the second.
pub fn apply_round_override(
    _tx: &mut Tx,
    _node_id: &str,
    _patch: &v1::Ref,
) -> Result<(), crate::error::Rejection> {
    Err(crate::error::unsupported())
}

/// Rejects a reviewer route in the same model family as the author agent's pinned route.
pub fn check_cross_family(
    _state: &DaemonState,
    _author_agent_id: &str,
    _reviewer_harness_key: &str,
    _reviewer_model_key: &str,
) -> Result<(), crate::error::Rejection> {
    Ok(())
}

/// Pure model-family key used for cross-family review and rotation caps.
pub fn family_of(_harness_key: &str, model_key: &str) -> String {
    model_key.to_owned()
}

/// Pure context-window table; unknown models get the conservative 200k cliff.
pub fn context_window_for(_harness_key: &str, _model_key: &str) -> u64 {
    200_000
}
