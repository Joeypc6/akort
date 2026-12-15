//! Plan DAG decisions: per-node revisions, file grants, typed review follow-ups, the triage and
//! landing gates, effect claims and atomic `plan_compact` with immutable archive tombstones.

use std::collections::{BTreeMap, BTreeSet};

use akort_proto::v1;
use akort_proto::v1::{CheckStatus, IssueCode, PlanNodeKind, TriageDisposition, Verdict};
use prost::Message;
use rusqlite::{OptionalExtension, params};

use crate::clock::ts;
use crate::error::{
    DaemonError, gate_blocked, invalid, issue, not_found, revision_conflict, unsupported,
};
use crate::mission::{
    bump, enum_field, expect_revision, meta, mission_of_agent, pause_phase, refresh_mission,
    required, revision, set_agent_state, target,
};
use crate::staging::{STAGED_BATCH_KIND, read_sealed};
use crate::state::{DaemonState, NodeMeta, agent_state, ref_id};
use crate::storage::{Accepted, Decision, Tx};

pub const MAX_GRANT_PATHS: usize = 512;
/// Cap on inline `CompactPlanRequest.selection`; larger selections go through a staged `selection_ref`.
pub const MAX_COMPACT_SELECTION: usize = 4096;

fn node_target(meta_field: &Option<v1::CommandMeta>) -> Result<String, crate::error::Rejection> {
    required(target(meta_field)?.node_id.as_ref())
}

fn live_node(tx: &Tx, node_id: &str) -> Result<v1::PlanNode, crate::error::Rejection> {
    tx.get::<v1::PlanNode>(node_id)
        .cloned()
        .ok_or_else(not_found)
}

fn put_node(tx: &mut Tx, mut node: v1::PlanNode) -> u64 {
    node.revision += 1;
    let rev = node.revision;
    tx.put(node);
    rev
}

pub(crate) fn add_node(
    tx: &mut Tx,
    mission_id: &str,
    repo_id: &str,
    mut node: v1::PlanNode,
) -> Result<v1::PlanNode, crate::error::Rejection> {
    let _: PlanNodeKind = enum_field("node.kind", node.kind)?;
    if node.id.is_empty() || tx.get::<v1::PlanNode>(&node.id).is_some() {
        return Err(invalid());
    }
    if is_node_archived(tx.sql, &node.id)? {
        return Err(issue(IssueCode::RevisionConflict));
    }
    node.revision = 1;
    node.gate_ref = Some(tx.make_ref("lane_blockers", &node.id, 0));
    tx.internal().nodes.insert(
        node.id.clone(),
        NodeMeta {
            mission_id: mission_id.to_owned(),
            repo_id: repo_id.to_owned(),
            ..Default::default()
        },
    );
    tx.put(node.clone());
    Ok(node)
}

fn reaches(state: &DaemonState, from: &str, to: &str) -> Option<Vec<String>> {
    let mut next: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in state.tables.edges.values() {
        next.entry(edge.prerequisite_id.as_str())
            .or_default()
            .push(edge.dependent_id.as_str());
    }
    let mut stack = vec![vec![from.to_owned()]];
    let mut seen = BTreeSet::new();
    while let Some(path) = stack.pop() {
        let last = path.last().cloned().unwrap_or_default();
        if last == to {
            return Some(path);
        }
        if !seen.insert(last.clone()) {
            continue;
        }
        for dependent in next.get(last.as_str()).into_iter().flatten() {
            let mut extended = path.clone();
            extended.push((*dependent).to_owned());
            stack.push(extended);
        }
    }
    None
}

/// Adds `prerequisite → dependent`, rejecting cycles with the offending path as the blocker ref.
pub(crate) fn add_edge(
    tx: &mut Tx,
    prerequisite: &str,
    dependent: &str,
    required_output: &str,
) -> Result<v1::Edge, crate::error::Rejection> {
    if prerequisite == dependent {
        return Err(invalid());
    }
    live_node(tx, prerequisite)?;
    live_node(tx, dependent)?;
    if let Some(path) = reaches(tx.state(), dependent, prerequisite) {
        let blockers = tx.make_ref("cycle", &path.join(">"), 0);
        return Err(invalid()
            .with_blockers(blockers)
            .with_count(path.len() as u64));
    }
    let id = format!("edge-{prerequisite}-{dependent}");
    let edge = v1::Edge {
        r#ref: Some(tx.make_ref("edges", &id, 1)),
        prerequisite_id: prerequisite.to_owned(),
        dependent_id: dependent.to_owned(),
        required_output: required_output.to_owned(),
    };
    tx.put(edge.clone());
    Ok(edge)
}

pub(crate) fn edit_node(tx: &mut Tx, request: &v1::EditNodeRequest) -> Decision {
    let node_id = node_target(&request.meta)?;
    let mut node = live_node(tx, &node_id)?;
    expect_revision(&request.meta, node.revision)?;
    let patch = request.patch_ref.clone().ok_or_else(invalid)?;
    match patch.kind.as_str() {
        "owner" => node.owner = patch.id,
        "exclusive_resource" => {
            node.exclusive_resource = (!patch.id.is_empty()).then_some(patch.id);
        }
        "worktree" => node.worktree_ref = Some(patch),
        _ => return Err(unsupported()),
    }
    let result = Some(tx.make_ref("plan_nodes", &node_id, node.revision + 1));
    let rev = put_node(tx, node);
    Ok(Accepted::completed(rev, result))
}

/// Canonical repository-relative path; rejects absolute, parent-escaping or empty paths.
pub fn canonical_path(path: &str) -> Option<String> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn lock_key(repo_id: &str, path: &str) -> String {
    format!("{repo_id}:{path}")
}

pub(crate) fn grant_files(tx: &mut Tx, request: &v1::GrantFilesRequest) -> Decision {
    let lane_id = node_target(&request.meta)?;
    live_node(tx, &lane_id)?;
    if request.batch_ref.is_some() {
        return Err(unsupported());
    }
    if request.repo_id.is_empty()
        || request.paths.is_empty()
        || request.paths.len() > MAX_GRANT_PATHS
    {
        return Err(invalid());
    }
    let mut paths = BTreeSet::new();
    for path in &request.paths {
        paths.insert(canonical_path(path).ok_or_else(invalid)?);
    }
    let conflicts: Vec<&v1::FileLock> = paths
        .iter()
        .filter_map(|path| tx.get::<v1::FileLock>(&lock_key(&request.repo_id, path)))
        .filter(|lock| lock.holder_lane_id != lane_id)
        .collect();
    if let Some(first) = conflicts.first() {
        return Err(issue(IssueCode::GateBlocked)
            .with_winner(first.r#ref.clone().unwrap_or_default())
            .with_count(conflicts.len() as u64));
    }
    let grant_id = tx.next_id("grant");
    let grant_ref = tx.make_ref("grants", &grant_id, 1);
    for path in paths {
        let key = lock_key(&request.repo_id, &path);
        if tx.get::<v1::FileLock>(&key).is_some() {
            continue;
        }
        let lock = v1::FileLock {
            r#ref: Some(tx.make_ref("file_locks", &key, 1)),
            repo_id: request.repo_id.clone(),
            canonical_path: path,
            holder_lane_id: lane_id.clone(),
            ownership_version: request.ownership_version,
            grant_ref: Some(grant_ref.clone()),
            acquired_at: Some(ts(tx.now)),
        };
        tx.put(lock);
    }
    Ok(Accepted::completed(1, Some(grant_ref)))
}

fn unsettled_claims(
    sql: &rusqlite::Connection,
    node_ids: &[String],
) -> Result<u64, crate::error::Rejection> {
    let mut count = 0u64;
    for node_id in node_ids {
        let found: i64 = sql
            .query_row(
                "SELECT COUNT(*) FROM effect_ledger WHERE target_kind = 'plan_nodes' AND target_id = ?1 AND state = 'claimed'",
                params![node_id],
                |row| row.get(0),
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        count += found as u64;
    }
    Ok(count)
}

pub(crate) fn release_files(tx: &mut Tx, request: &v1::ReleaseFilesRequest) -> Decision {
    let grant = request.grant_ref.clone().ok_or_else(invalid)?;
    let held: Vec<(String, String)> = tx
        .rows::<v1::FileLock>()
        .iter()
        .filter(|(_, lock)| lock.grant_ref.as_ref().is_some_and(|g| g.id == grant.id))
        .map(|(key, lock)| (key.clone(), lock.holder_lane_id.clone()))
        .collect();
    let Some((_, lane)) = held.first().cloned() else {
        return Err(not_found());
    };
    if unsettled_claims(tx.sql, std::slice::from_ref(&lane))? > 0 {
        return Err(issue(IssueCode::GateBlocked));
    }
    for (key, _) in held {
        tx.remove::<v1::FileLock>(&key);
    }
    Ok(Accepted::completed(grant.revision + 1, Some(grant)))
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

fn check_evidence_ref(tx: &Tx, evidence: Option<&v1::Ref>) -> Result<(), crate::error::Rejection> {
    let Some(ev) = evidence else {
        return Ok(());
    };
    if !ev.environment_id.is_empty() && ev.environment_id != tx.env {
        return Err(issue(IssueCode::PermissionDenied));
    }
    if ev.id.is_empty() {
        return Ok(());
    }
    let Some(agent_mission) = crate::authz::canonical_agent_mission(tx.state(), tx.actor) else {
        return Ok(());
    };
    if ev.kind == STAGED_BATCH_KIND {
        let authorized = tx
            .internal_ref()
            .staged_bindings
            .get(&ev.id)
            .is_some_and(|b| b.principal_id == tx.actor && b.environment_id == tx.env);
        if !authorized {
            return Err(issue(IssueCode::PermissionDenied));
        }
        return Ok(());
    }
    let base_id = ev.id.split('/').next().unwrap_or(&ev.id);
    if let Some(artifact) = tx
        .get::<v1::Artifact>(&ev.id)
        .or_else(|| tx.get::<v1::Artifact>(base_id))
    {
        if !crate::authz::artifact_readable_by_mission(
            tx.state(),
            agent_mission,
            tx.actor,
            artifact,
        ) {
            return Err(issue(IssueCode::PermissionDenied));
        }
    } else if tx.get::<v1::Chunk>(&ev.id).is_some() {
        return Err(issue(IssueCode::PermissionDenied));
    }
    Ok(())
}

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

fn finding_state(finding: &v1::Finding) -> Option<v1::FindingState> {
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

fn prerequisite_blockers(state: &DaemonState, env: &str, lane_id: &str) -> Vec<v1::Blocker> {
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

fn try_decode_preconditions(bytes: &[u8]) -> Option<Vec<v1::NodeRevisionPrecondition>> {
    let mut slice = bytes;
    let mut rows = Vec::new();
    while !slice.is_empty() {
        let row = v1::NodeRevisionPrecondition::decode_length_delimited(&mut slice).ok()?;
        if row.node_id.is_empty() || row.node_id.contains('\n') || row.node_id.contains('\r') {
            return None;
        }
        rows.push(row);
    }
    (!rows.is_empty()).then_some(rows)
}

pub(crate) fn decode_run_selection_bytes(
    bytes: &[u8],
) -> Result<(BTreeSet<String>, Option<Vec<v1::NodeRevisionPrecondition>>), crate::error::Rejection>
{
    if let Some(preconditions) = try_decode_preconditions(bytes) {
        let ids = preconditions
            .iter()
            .map(|item| item.node_id.clone())
            .collect();
        return Ok((ids, Some(preconditions)));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let ids = text
        .lines()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    Ok((ids, None))
}

fn decode_run_selection(
    tx: &Tx,
    mission_id: &str,
    selection_ref: &v1::Ref,
    consumer: &v1::Target,
) -> Result<BTreeSet<String>, crate::error::Rejection> {
    if selection_ref.kind == STAGED_BATCH_KIND {
        let bytes = read_sealed(tx, selection_ref, v1::StagePurpose::RunSelection, consumer)?;
        let (ids, preconditions) = decode_run_selection_bytes(&bytes)?;
        for id in &ids {
            if tx
                .internal_ref()
                .nodes
                .get(id)
                .is_some_and(|meta| !meta.mission_id.is_empty() && meta.mission_id != mission_id)
            {
                return Err(issue(IssueCode::PermissionDenied));
            }
        }
        if let Some(preconditions) = preconditions {
            for item in preconditions {
                if item.expected_revision != 0
                    && let Some(node) = tx.get::<v1::PlanNode>(&item.node_id)
                    && node.revision != item.expected_revision
                {
                    return Err(revision_conflict(node.revision).with_winner(tx.make_ref(
                        "plan_nodes",
                        &node.id,
                        node.revision,
                    )));
                }
            }
        }
        return Ok(ids);
    }
    if selection_ref.id.is_empty() {
        return Err(invalid());
    }
    if tx
        .internal_ref()
        .nodes
        .get(&selection_ref.id)
        .is_some_and(|meta| !meta.mission_id.is_empty() && meta.mission_id != mission_id)
    {
        return Err(issue(IssueCode::PermissionDenied));
    }
    Ok(BTreeSet::from([selection_ref.id.clone()]))
}

/// Whether `run_ready` would launch `node`: in `mission_id`, idle, owner not running, prerequisites done.
pub fn node_launchable(state: &DaemonState, mission_id: &str, node: &v1::PlanNode) -> bool {
    let Some(node_meta) = state.internal.nodes.get(&node.id) else {
        return false;
    };
    if node_meta.mission_id != mission_id || node_meta.done || node_meta.running {
        return false;
    }
    let owner_running = !node.owner.is_empty()
        && state
            .get::<v1::Agent>(&node.owner)
            .is_some_and(|a| agent_state(a) == Some(v1::AgentState::Running));
    if owner_running {
        return false;
    }
    state
        .rows::<v1::Edge>()
        .values()
        .filter(|edge| edge.dependent_id == node.id)
        .all(|edge| {
            state
                .get::<v1::PlanNode>(&edge.prerequisite_id)
                .is_none_or(|_| {
                    state
                        .internal
                        .nodes
                        .get(&edge.prerequisite_id)
                        .is_some_and(|meta| meta.done)
                })
        })
}

pub(crate) fn run_ready(tx: &mut Tx, request: &v1::RunReadyRequest) -> Decision {
    let consumer = target(&request.meta)?.clone();
    let mission_id = required(consumer.mission_id.as_ref())?;
    let mission = tx
        .get::<v1::Mission>(&mission_id)
        .cloned()
        .ok_or_else(not_found)?;
    if mission.archived || pause_phase(&mission) != v1::PausePhase::Live {
        return Err(gate_blocked(
            tx.make_ref("mission_paused", &mission_id, revision(&mission.r#ref)),
            1,
        ));
    }
    let filter_ids = match &request.selection_ref {
        Some(selection_ref) => Some(decode_run_selection(
            tx,
            &mission_id,
            selection_ref,
            &consumer,
        )?),
        None => None,
    };
    let ready: Vec<v1::PlanNode> = tx
        .rows::<v1::PlanNode>()
        .values()
        .filter(|node| {
            filter_ids
                .as_ref()
                .is_none_or(|filter| filter.contains(&node.id))
                && node_launchable(tx.state(), &mission_id, node)
        })
        .cloned()
        .collect();
    let launched_count = ready.len() as u64;
    let mut woke_agent = false;
    for node in ready {
        let node_id = node.id.clone();
        let owner = node.owner.clone();
        tx.internal().nodes.entry(node_id).or_default().running = true;
        put_node(tx, node);
        if !owner.is_empty()
            && tx.get::<v1::Agent>(&owner).is_some_and(|a| {
                matches!(
                    agent_state(a),
                    Some(v1::AgentState::Queued | v1::AgentState::Waiting)
                )
            })
        {
            set_agent_state(tx, &owner, v1::AgentState::Running);
            woke_agent = true;
        }
    }
    if woke_agent {
        refresh_mission(tx, &mission_id);
    }
    let mission_ref = tx
        .get::<v1::Mission>(&mission_id)
        .and_then(|m| m.r#ref.clone())
        .or(mission.r#ref);
    Ok(Accepted::intent(launched_count, mission_ref))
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

pub(crate) fn retry_landing(tx: &mut Tx, request: &v1::RetryLandingRequest) -> Decision {
    let tgt = target(&request.meta)?;
    let stage_ref = request.stage_receipt.clone().ok_or_else(invalid)?;
    let mut stage = tx
        .get::<v1::LandingStage>(&stage_ref.id)
        .cloned()
        .ok_or_else(not_found)?;
    if tgt
        .node_id
        .as_deref()
        .is_some_and(|nid| !nid.is_empty() && nid != stage.lane_id)
    {
        return Err(invalid());
    }
    if tgt
        .entity_id
        .as_deref()
        .is_some_and(|eid| !eid.is_empty() && eid != stage_ref.id && eid != stage.lane_id)
    {
        return Err(invalid());
    }
    let state = stage
        .state
        .and_then(|raw| v1::LandingStageState::try_from(raw).ok());
    if !matches!(
        state,
        Some(v1::LandingStageState::Failed | v1::LandingStageState::Ambiguous)
    ) {
        return Err(issue(IssueCode::GateBlocked));
    }
    stage.state = Some(v1::LandingStageState::Pending as i32);
    let rev = bump(&mut stage.r#ref);
    tx.enqueue(
        format!("{}#retry{rev}", stage_ref.id),
        "retry_landing",
        ("plan_nodes", &stage.lane_id),
        Vec::new(),
    );
    let result = stage.r#ref.clone();
    tx.put(stage);
    Ok(Accepted::intent(rev, result))
}

pub(crate) fn link_pr(tx: &mut Tx, request: &v1::LinkPrRequest) -> Decision {
    let lane_id = node_target(&request.meta)?;
    live_node(tx, &lane_id)?;
    if request.repo_id.is_empty() || request.number == 0 {
        return Err(invalid());
    }
    let id = format!("pr-{}-{}", request.repo_id, request.number);
    if let Some(existing) = tx.get::<v1::PullRequest>(&id)
        && existing.lane_id != lane_id
    {
        return Err(crate::error::conflict_with(
            IssueCode::RevisionConflict,
            existing.r#ref.clone().unwrap_or_default(),
        ));
    }
    let mut pr = tx
        .get::<v1::PullRequest>(&id)
        .cloned()
        .unwrap_or_else(|| v1::PullRequest {
            r#ref: Some(tx.make_ref("prs", &id, 0)),
            forge_key: "github".to_owned(),
            repo_id: request.repo_id.clone(),
            number: request.number,
            lane_id: lane_id.clone(),
            queue_state: Some(v1::MergeQueueState::NotQueued as i32),
            ..Default::default()
        });
    pr.gate_ref = Some(tx.make_ref("lane_blockers", &lane_id, 0));
    let rev = bump(&mut pr.r#ref);
    let result = pr.r#ref.clone();
    tx.put(pr);
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn watch_pr(tx: &mut Tx, request: &v1::WatchPrRequest) -> Decision {
    let tgt = target(&request.meta)?;
    let pr_id = required(tgt.entity_id.as_ref())?;
    let mut pr = tx
        .get::<v1::PullRequest>(&pr_id)
        .cloned()
        .ok_or_else(not_found)?;
    if tgt
        .node_id
        .as_deref()
        .is_some_and(|nid| !nid.is_empty() && nid != pr.lane_id)
    {
        return Err(invalid());
    }
    pr.watched = request.enabled;
    let rev = bump(&mut pr.r#ref);
    let result = pr.r#ref.clone();
    tx.put(pr);
    let any_watched = tx.rows::<v1::PullRequest>().values().any(|p| p.watched);
    if let Some(mut watcher) = tx.get::<v1::Watcher>("watcher-prs").cloned()
        && watcher.enabled != any_watched
    {
        let internal = tx.internal();
        internal.removed_watcher_missions.remove("watcher-prs");
        internal.removed_watcher_targets.remove("watcher-prs");
        watcher.enabled = any_watched;
        let agent_id = watcher.root_id.clone();
        bump(&mut watcher.r#ref);
        tx.put(watcher);
        let next_state = if any_watched {
            v1::AgentState::Waiting
        } else {
            v1::AgentState::Stopped
        };
        set_agent_state(tx, &agent_id, next_state);
        if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id) {
            refresh_mission(tx, &mission_id);
        }
    }
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn approve_pr(tx: &mut Tx, request: &v1::ApprovePrRequest) -> Decision {
    let tgt = target(&request.meta)?;
    let pr_id = required(tgt.entity_id.as_ref())?;
    let mut pr = tx
        .get::<v1::PullRequest>(&pr_id)
        .cloned()
        .ok_or_else(not_found)?;
    if tgt
        .node_id
        .as_deref()
        .is_some_and(|nid| !nid.is_empty() && nid != pr.lane_id)
    {
        return Err(invalid());
    }
    if request.head_sha.is_empty() {
        return Err(invalid());
    }
    if request.head_sha != pr.head_sha {
        return Err(revision_conflict(revision(&pr.r#ref))
            .with_winner(pr.r#ref.clone().unwrap_or_default()));
    }
    pr.approved_head_sha = Some(request.head_sha.clone());
    let rev = bump(&mut pr.r#ref);
    let result = pr.r#ref.clone();
    tx.put(pr);
    Ok(Accepted::completed(rev, result))
}

fn resolve_review_thread_and_pr(
    tx: &Tx,
    thread_id: &str,
    tgt: &v1::Target,
) -> Result<(v1::ReviewThread, v1::PullRequest), crate::error::Rejection> {
    if thread_id.is_empty() {
        return Err(invalid());
    }
    let thread = tx
        .get::<v1::ReviewThread>(thread_id)
        .cloned()
        .ok_or_else(not_found)?;
    let pr = tx
        .get::<v1::PullRequest>(&thread.pr_id)
        .cloned()
        .ok_or_else(not_found)?;
    if tgt
        .entity_id
        .as_deref()
        .is_some_and(|eid| !eid.is_empty() && eid != thread_id && eid != thread.pr_id)
    {
        return Err(invalid());
    }
    if tgt
        .node_id
        .as_deref()
        .is_some_and(|nid| !nid.is_empty() && nid != pr.lane_id)
    {
        return Err(invalid());
    }
    if let Some(target_mission) = tgt.mission_id.as_deref().filter(|m| !m.is_empty()) {
        let pr_mission = tx
            .internal_ref()
            .nodes
            .get(&pr.lane_id)
            .map(|m| m.mission_id.as_str())
            .filter(|m| !m.is_empty());
        if pr_mission != Some(target_mission) {
            return Err(invalid());
        }
    }
    Ok((thread, pr))
}

pub(crate) fn reply(tx: &mut Tx, request: &v1::ReplyRequest) -> Decision {
    let consumer = target(&request.meta)?.clone();
    let msg_ref = request.message_ref.as_ref().ok_or_else(invalid)?;
    if msg_ref.id.is_empty() {
        return Err(invalid());
    }
    if msg_ref.kind == STAGED_BATCH_KIND {
        read_sealed(tx, msg_ref, v1::StagePurpose::MessageBody, &consumer)?;
    }
    let (mut thread, pr) = resolve_review_thread_and_pr(tx, &request.thread_id, &consumer)?;
    if request.head_sha != pr.head_sha {
        return Err(issue(IssueCode::StaleTurn));
    }
    thread.comment_count += 1;
    let rev = bump(&mut thread.r#ref);
    let result = thread.r#ref.clone();
    tx.put(thread);
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn resolve_thread(tx: &mut Tx, request: &v1::ResolveThreadRequest) -> Decision {
    let consumer = target(&request.meta)?;
    let (mut thread, mut pr) = resolve_review_thread_and_pr(tx, &request.thread_id, consumer)?;
    let was_resolved = thread.resolved;
    thread.resolved = request.resolved;
    let rev = bump(&mut thread.r#ref);
    let result = thread.r#ref.clone();
    tx.put(thread);
    if was_resolved != request.resolved {
        pr.unresolved_count = if request.resolved {
            pr.unresolved_count.saturating_sub(1)
        } else {
            pr.unresolved_count + 1
        };
        bump(&mut pr.r#ref);
        tx.put(pr);
    }
    Ok(Accepted::completed(rev, result))
}

/// Forge observation of a check result on a PR head.
pub(crate) fn observe_check(
    tx: &mut Tx,
    pr_id: &str,
    name: &str,
    head_sha: &str,
    status: CheckStatus,
) -> Result<(), crate::error::Rejection> {
    tx.get::<v1::PullRequest>(pr_id).ok_or_else(not_found)?;
    let id = format!("check-{pr_id}-{name}");
    let mut check = tx
        .get::<v1::PrCheck>(&id)
        .cloned()
        .unwrap_or_else(|| v1::PrCheck {
            r#ref: Some(tx.make_ref("pr_checks", &id, 0)),
            pr_id: pr_id.to_owned(),
            name: name.to_owned(),
            ..Default::default()
        });
    check.status = Some(status as i32);
    check.head_sha = head_sha.to_owned();
    check.completed_at = matches!(
        status,
        CheckStatus::Success | CheckStatus::Failure | CheckStatus::Skipped | CheckStatus::Cancelled
    )
    .then(|| ts(tx.now));
    bump(&mut check.r#ref);
    tx.put(check);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    Settled,
    Duplicate,
    /// Recorded against an archived node: no reopen, no new effect, no wake.
    ArchivedObservation {
        conflicting: bool,
    },
    AlreadyObserved,
}

pub(crate) fn is_node_archived(
    sql: &rusqlite::Connection,
    node_id: &str,
) -> Result<bool, crate::error::Rejection> {
    sql.query_row(
        "SELECT 1 FROM archived_plan_nodes WHERE node_id = ?1 LIMIT 1",
        params![node_id],
        |_| Ok(()),
    )
    .optional()
    .map(|found| found.is_some())
    .map_err(|_| issue(IssueCode::Unsupported))
}

fn is_archived(
    sql: &rusqlite::Connection,
    mission_id: &str,
    node_id: &str,
) -> Result<bool, crate::error::Rejection> {
    sql.query_row(
        "SELECT 1 FROM archived_plan_nodes WHERE mission_id = ?1 AND node_id = ?2",
        params![mission_id, node_id],
        |_| Ok(()),
    )
    .optional()
    .map(|found| found.is_some())
    .map_err(|_| issue(IssueCode::Unsupported))
}

/// Boot: binds landing intents written before outbox targets existed to their lane.
pub(crate) fn backfill_outbox_targets(tx: &mut Tx) -> Result<(), crate::error::Rejection> {
    let untargeted: Vec<(String, String)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT intent_key, kind FROM outbox WHERE target_id = '' AND kind IN ('land_lane', 'retry_landing')",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|_| issue(IssueCode::Unsupported))?;
        rows.collect::<Result<_, _>>()
            .map_err(|_| issue(IssueCode::Unsupported))?
    };
    for (key, kind) in untargeted {
        let stage_prefix = match kind.as_str() {
            "land_lane" => format!("{key}:"),
            _ => key.split("#retry").next().unwrap_or_default().to_owned(),
        };
        let lane = tx
            .rows::<v1::LandingStage>()
            .range(stage_prefix.clone()..)
            .take_while(|(id, _)| id.starts_with(&stage_prefix))
            .map(|(_, stage)| stage.lane_id.clone())
            .next()
            .ok_or_else(not_found)?;
        tx.sql
            .execute(
                "UPDATE outbox SET target_kind = 'plan_nodes', target_id = ?2 WHERE intent_key = ?1",
                params![key, lane],
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
    }
    Ok(())
}

/// Every unfinished outbox intent (verify, land, retry, effect, ...) targeting one of the nodes.
fn pending_lane_intents(
    sql: &rusqlite::Connection,
    node_ids: &[String],
) -> Result<u64, crate::error::Rejection> {
    let mut stmt = sql
        .prepare_cached(
            "SELECT COUNT(*) FROM outbox WHERE target_kind = 'plan_nodes' AND target_id = ?1 AND state != 'done'",
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let mut count = 0u64;
    for node_id in node_ids {
        let found: i64 = stmt
            .query_row(params![node_id], |row| row.get(0))
            .map_err(|_| issue(IssueCode::Unsupported))?;
        count += found as u64;
    }
    Ok(count)
}

fn open_blocking_findings(state: &DaemonState, lane_id: &str) -> u64 {
    state
        .tables
        .findings
        .values()
        .filter(|finding| {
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
            finding.lane_id == lane_id && finding.kind.is_none() && blocking && open
        })
        .count() as u64
}

/// Claims an effect against a live node; a claim racing after the node was folded fails.
pub(crate) fn claim_effect(
    tx: &mut Tx,
    effect_key: &str,
    node_id: &str,
) -> Result<u64, crate::error::Rejection> {
    let existing: Option<(i64, String)> = tx
        .sql
        .query_row(
            "SELECT claim_generation, state FROM effect_ledger WHERE effect_key = ?1",
            params![effect_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    if let Some((generation, _)) = existing {
        return Ok(generation as u64);
    }
    if tx.get::<v1::PlanNode>(node_id).is_none() {
        return Err(issue(IssueCode::GateBlocked));
    }
    let mission_id = tx
        .internal_ref()
        .nodes
        .get(node_id)
        .map(|meta| meta.mission_id.clone())
        .unwrap_or_default();
    tx.sql
        .execute(
            "INSERT INTO effect_ledger (effect_key, mission_id, target_kind, target_id, claim_generation, state, claimed_cursor)
             VALUES (?1, ?2, 'plan_nodes', ?3, 1, 'claimed', ?4)",
            params![effect_key, mission_id, node_id, tx.next_cursor as i64],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    tx.enqueue(
        effect_key.to_owned(),
        "effect",
        ("plan_nodes", node_id),
        Vec::new(),
    );
    Ok(1)
}

/// Settles by effect key and original node ID before any live-node validation.
pub(crate) fn settle_effect(
    tx: &mut Tx,
    effect_key: &str,
    observation_id: &str,
    outcome: &str,
) -> Result<SettleOutcome, crate::error::Rejection> {
    let row: Option<(String, String, String, Option<String>)> = tx
        .sql
        .query_row(
            "SELECT mission_id, target_id, state, outcome FROM effect_ledger WHERE effect_key = ?1",
            params![effect_key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let (mission_id, node_id, state, terminal) = row.ok_or_else(not_found)?;
    let seen: bool = tx
        .sql
        .query_row(
            "SELECT 1 FROM effect_observations WHERE effect_key = ?1 AND observation_id = ?2",
            params![effect_key, observation_id],
            |_| Ok(()),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?
        .is_some();
    if seen {
        return Ok(SettleOutcome::AlreadyObserved);
    }
    let archived = is_archived(tx.sql, &mission_id, &node_id)?;
    let conflicting = terminal.as_deref().is_some_and(|t| t != outcome);
    tx.sql
        .execute(
            "INSERT INTO effect_observations (effect_key, observation_id, outcome, archived, conflicting, observed_cursor) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![effect_key, observation_id, outcome, archived, conflicting, tx.next_cursor as i64],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    if archived {
        return Ok(SettleOutcome::ArchivedObservation { conflicting });
    }
    if state == "settled" {
        return Ok(SettleOutcome::Duplicate);
    }
    tx.sql
        .execute(
            "UPDATE effect_ledger SET state = 'settled', outcome = ?2, settled_observation_id = ?3, settled_cursor = ?4 WHERE effect_key = ?1",
            params![effect_key, outcome, observation_id, tx.next_cursor as i64],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
            params![effect_key],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(SettleOutcome::Settled)
}

pub(crate) fn compact_plan(tx: &mut Tx, request: &v1::CompactPlanRequest) -> Decision {
    let meta = meta(&request.meta)?;
    if request.milestone_id.is_empty() {
        return Err(invalid());
    }
    if let Some(entity) = meta.target.as_ref().and_then(|t| t.entity_id.as_ref())
        && !entity.is_empty()
        && entity != &request.milestone_id
    {
        return Err(invalid());
    }
    let selection = match (request.selection.is_empty(), &request.selection_ref) {
        (false, None) if request.selection.len() <= MAX_COMPACT_SELECTION => {
            request.selection.clone()
        }
        (true, Some(selection_ref)) => {
            let consumer = meta.target.clone().ok_or_else(invalid)?;
            crate::staging::read_rows::<v1::NodeRevisionPrecondition>(
                tx,
                selection_ref,
                v1::StagePurpose::PlanCompactSelection,
                &consumer,
            )?
        }
        _ => return Err(invalid()),
    };
    if selection.is_empty() {
        return Err(invalid());
    }
    if tx
        .get::<v1::MilestoneSummary>(&request.milestone_id)
        .is_some()
    {
        return Err(issue(IssueCode::RevisionConflict));
    }

    let mut selected: Vec<v1::PlanNode> = Vec::with_capacity(selection.len());
    let mut ids = BTreeSet::new();
    let mut mission_id: Option<String> = None;
    for precondition in &selection {
        if precondition.node_id.is_empty()
            || precondition.expected_revision == 0
            || !ids.insert(precondition.node_id.clone())
        {
            return Err(invalid());
        }
        let node = live_node(tx, &precondition.node_id)?;
        if node.revision != precondition.expected_revision {
            return Err(revision_conflict(node.revision).with_winner(tx.make_ref(
                "plan_nodes",
                &node.id,
                node.revision,
            )));
        }
        let node_meta = tx
            .internal_ref()
            .nodes
            .get(&node.id)
            .cloned()
            .unwrap_or_default();
        if !node_meta.done {
            return Err(gate_blocked(
                tx.make_ref("plan_nodes", &node.id, node.revision),
                1,
            ));
        }
        if matches!(
            node_meta.attestation.as_ref(),
            Some(att) if att.passed != Some(true)
        ) {
            return Err(gate_blocked(
                tx.make_ref("attestations", &node.id, node.revision),
                1,
            ));
        }
        if node_meta.mission_id.is_empty() {
            return Err(invalid());
        }
        if let Some(target_mission) = meta
            .target
            .as_ref()
            .and_then(|t| t.mission_id.as_deref())
            .filter(|m| !m.is_empty())
            && target_mission != node_meta.mission_id
        {
            return Err(invalid());
        }
        match &mission_id {
            None => mission_id = Some(node_meta.mission_id.clone()),
            Some(existing) if *existing != node_meta.mission_id => return Err(invalid()),
            Some(_) => {}
        }
        let untriaged_count = untriaged(tx.state(), &node.id).len() as u64;
        if untriaged_count > 0 {
            return Err(gate_blocked(
                tx.make_ref("lane_triage", &node.id, 0),
                untriaged_count,
            ));
        }
        let blockers = if lane_pr(tx.state(), &node.id).is_some() {
            lane_blockers(tx.state(), tx.env, &node.id, None).len() as u64
        } else {
            prerequisite_blockers(tx.state(), tx.env, &node.id).len() as u64
                + open_blocking_findings(tx.state(), &node.id)
        };
        if blockers > 0 {
            return Err(gate_blocked(
                tx.make_ref("lane_blockers", &node.id, node.revision),
                blockers,
            ));
        }
        selected.push(node);
    }
    let mission_id = mission_id.unwrap_or_default();
    let id_list: Vec<String> = ids.iter().cloned().collect();

    // file_locks: no active ownership grant held by a selected node.
    let grants = tx
        .rows::<v1::FileLock>()
        .values()
        .filter(|lock| ids.contains(&lock.holder_lane_id))
        .count() as u64;
    if grants > 0 {
        return Err(gate_blocked(
            tx.make_ref("file_locks", &request.milestone_id, 0),
            grants,
        ));
    }
    // leases: no live runtime lease or queued waiter held by a selected node.
    let leases = tx
        .rows::<v1::Lease>()
        .values()
        .filter(|lease| ids.contains(&lease.holder_id))
        .count() as u64
        + tx.rows::<v1::Waiter>()
            .values()
            .filter(|waiter| ids.contains(&waiter.holder_id))
            .count() as u64;
    if leases > 0 {
        return Err(gate_blocked(
            tx.make_ref("leases", &request.milestone_id, 0),
            leases,
        ));
    }
    // effect_ledger: no pending or unsettled claim targeting a selected node.
    let claims = unsettled_claims(tx.sql, &id_list)?;
    if claims > 0 {
        return Err(gate_blocked(
            tx.make_ref("effect_ledger", &request.milestone_id, 0),
            claims,
        ));
    }

    let pending_effects = pending_lane_intents(tx.sql, &id_list)?;
    if pending_effects > 0 {
        return Err(gate_blocked(
            tx.make_ref("outbox", &request.milestone_id, 0),
            pending_effects,
        ));
    }

    let archived_cursor = tx.next_cursor as i64;
    for (ordinal, node) in selected.iter().enumerate() {
        let archived = v1::ArchivedNode {
            r#ref: Some(tx.make_ref("archived_plan_nodes", &node.id, node.revision)),
            milestone_id: request.milestone_id.clone(),
            node_id: node.id.clone(),
            range_ordinal: ordinal as u64,
            final_revision: node.revision,
            kind: node.kind,
            reviewed_sha: node.reviewed_sha.clone().unwrap_or_default(),
            evidence_ref: node.gate_ref.clone(),
        };
        tx.sql
            .execute(
                "INSERT INTO archived_plan_nodes (mission_id, node_id, milestone_id, range_ordinal, final_revision, body, archived_cursor)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    mission_id,
                    node.id,
                    request.milestone_id,
                    ordinal as i64,
                    node.revision as i64,
                    archived.encode_to_vec(),
                    archived_cursor
                ],
            )
            .map_err(|_| issue(IssueCode::RevisionConflict))?;
    }
    let edges: Vec<v1::Edge> = tx.rows::<v1::Edge>().values().cloned().collect();
    let mut live_blockers = 0u64;
    for mut edge in edges {
        let from_inside = ids.contains(&edge.prerequisite_id);
        let to_inside = ids.contains(&edge.dependent_id);
        let key = ref_id(&edge.r#ref);
        match (from_inside, to_inside) {
            (true, true) => {
                tx.remove::<v1::Edge>(&key);
            }
            (true, false) => {
                edge.prerequisite_id = request.milestone_id.clone();
                bump(&mut edge.r#ref);
                tx.put(edge);
            }
            (false, true) => {
                edge.dependent_id = request.milestone_id.clone();
                bump(&mut edge.r#ref);
                tx.put(edge);
                live_blockers += 1;
            }
            (false, false) => {}
        }
    }
    for node in &selected {
        tx.remove::<v1::PlanNode>(&node.id);
        tx.internal().nodes.remove(&node.id);
    }
    let milestone = v1::MilestoneSummary {
        r#ref: Some(tx.make_ref("milestones", &request.milestone_id, 1)),
        title: request.milestone_id.clone(),
        boundary_node_id: request.milestone_id.clone(),
        archived_count: selected.len() as u64,
        live_blocker_count: live_blockers,
        evidence_ref: Some(tx.make_ref("archived_plan_nodes", &request.milestone_id, 0)),
        compacted_at: Some(ts(tx.now)),
    };
    let result = milestone.r#ref.clone();
    tx.put(milestone);
    Ok(Accepted::completed(1, result))
}

pub fn read_milestone_range(
    conn: &rusqlite::Connection,
    milestone_id: &str,
    from: u64,
    to: u64,
) -> Result<Vec<v1::ArchivedNode>, DaemonError> {
    let mut stmt = conn.prepare(
        "SELECT body FROM archived_plan_nodes WHERE milestone_id = ?1 AND range_ordinal >= ?2 AND range_ordinal <= ?3 ORDER BY range_ordinal",
    )?;
    let upper = if to == 0 { i64::MAX } else { to as i64 };
    let mut rows = stmt.query(params![milestone_id, from as i64, upper])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let body: Vec<u8> = row.get(0)?;
        out.push(v1::ArchivedNode::decode(body.as_slice())?);
    }
    Ok(out)
}
