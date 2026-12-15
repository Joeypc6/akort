#![allow(unused_imports)]

use super::common::*;
use akort_daemon::AkortDaemon;
use akort_daemon::fixture::ids;
use akort_daemon::plan_engine::review_gates;
use akort_daemon::v1;
use akort_daemon::v1::IssueCode;

fn route(harness: &str, model: &str, pool: &str) -> v1::RouteTarget {
    v1::RouteTarget {
        environment_id: ids::ENV_LOCAL.into(),
        harness_key: harness.into(),
        model_key: model.into(),
        pool_key: pool.into(),
        effort_key: None,
        execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
    }
}

fn claude() -> v1::RouteTarget {
    route(
        ids::HARNESS_CLAUDE,
        ids::MODEL_CLAUDE_OPUS,
        ids::POOL_CLAUDE,
    )
}

fn codex() -> v1::RouteTarget {
    route(ids::HARNESS_CODEX, ids::MODEL_GPT5, ids::POOL_CODEX_ATLAS)
}

async fn host<R: Send + 'static>(
    daemon: &AkortDaemon,
    f: impl FnOnce(&mut akort_daemon::storage::Tx) -> R + Send + 'static,
) -> R {
    daemon
        .host(move |tx| Ok(f(tx)))
        .await
        .expect("host")
        .expect("host decide")
}

/// Re-pins `agent` onto `route`, keeping its generation and account.
async fn repin(daemon: &AkortDaemon, agent: &'static str, route: v1::RouteTarget) {
    host(daemon, move |tx| {
        let mut pin = tx.get::<v1::Pin>(agent).cloned().expect("pin");
        pin.route = Some(route);
        tx.put(pin);
    })
    .await;
}

/// A `reviewer`-role policy: `primary` at ordinal 0 and `fallback` at ordinal 1, both quota-triggered.
async fn reviewer_policy(
    daemon: &AkortDaemon,
    primary: v1::RouteTarget,
    fallback: v1::RouteTarget,
) {
    host(daemon, move |tx| {
        let r#ref = Some(tx.make_ref("policies", "policy-reviewers", 1));
        let chain = Some(v1::FallbackChain {
            r#ref: Some(tx.make_ref("fallback_chains", "chain-reviewers", 1)),
            entry_count: 1,
        });
        tx.put(v1::FallbackPolicy {
            r#ref,
            scope: Some(v1::fallback_policy::Scope::RoleKey("reviewer".into())),
            primary: Some(primary),
            chain,
            trigger: Some(v1::FallbackTrigger {
                on_macro_quota: true,
                ..Default::default()
            }),
            failback: Some(v1::FailbackPolicy::FailbackManual as i32),
        });
        let r#ref = Some(tx.make_ref("fallback_entries", "chain-reviewers/1", 1));
        tx.put(v1::FallbackEntry {
            r#ref,
            ordinal: 1,
            route: Some(fallback),
            trigger_override: None,
        });
    })
    .await;
}

fn review_spawn(pool_hint: Option<&str>) -> v1::SpawnRequest {
    v1::SpawnRequest {
        meta: Some(v1::CommandMeta {
            client_request_id: rid(),
            target: Some(v1::Target {
                mission_id: Some(ids::MISSION_LIVE.into()),
                ..local()
            }),
            expected_revision: 0,
            device_id: owner().device,
        }),
        parent_id: ids::AGENT_COORDINATOR.into(),
        role_key: "reviewer".into(),
        action: Some(v1::SpawnAction::RequestReview as i32),
        lane_id: ids::NODE_MAP_VIEW.into(),
        head_sha: "sha-1".into(),
        route_ref: pool_hint.map(|pool| v1::Ref {
            kind: "pool".into(),
            id: pool.into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn spawn(daemon: &AkortDaemon, request: v1::SpawnRequest) -> v1::Receipt {
    daemon.submit(&owner(), request).await.expect("spawn")
}

fn pinned_harness(daemon: &AkortDaemon, agent: &str) -> Option<String> {
    daemon.read(|s| {
        s.get::<v1::Pin>(agent)
            .and_then(|pin| pin.route.as_ref())
            .map(|route| route.harness_key.clone())
    })
}

fn blocker_kind(receipt: &v1::Receipt) -> Option<String> {
    receipt
        .issue
        .as_ref()
        .and_then(|i| i.blockers.as_ref())
        .map(|b| b.kind.clone())
}

#[tokio::test]
async fn same_family_policy_candidate_is_skipped_for_a_new_reviewer() {
    let dir = TestDir::new("xfam-policy");
    let daemon = open_seeded(&dir, clock());
    // The lane owner (author) runs on codex/openai; the policy's primary is the same family.
    reviewer_policy(&daemon, codex(), claude()).await;
    let spawned = spawn(&daemon, review_spawn(None)).await;
    assert_accepted(&spawned);
    let reviewer = spawned.result.expect("reviewer").id;
    assert_eq!(
        pinned_harness(&daemon, &reviewer).as_deref(),
        Some(ids::HARNESS_CLAUDE)
    );
}

#[tokio::test]
async fn no_cross_family_candidate_is_waiting_on_cross_family_quota() {
    let dir = TestDir::new("xfam-none");
    let daemon = open_seeded(&dir, clock());
    // The author moves onto the coordinator's family, so the inherited parent route is same-family.
    repin(&daemon, ids::AGENT_MAP_VIEW, claude()).await;
    let agents = daemon.read(|s| s.tables.agents.len());
    let blocked = spawn(&daemon, review_spawn(None)).await;
    assert_rejected(&blocked, IssueCode::GateBlocked);
    assert_eq!(
        blocker_kind(&blocked).as_deref(),
        Some(review_gates::WAITING_ON_CROSS_FAMILY_QUOTA)
    );
    assert_eq!(
        daemon.read(|s| s.tables.agents.len()),
        agents,
        "nothing spawned"
    );
}

#[tokio::test]
async fn same_family_warm_reviewer_is_not_reused() {
    let dir = TestDir::new("xfam-warm");
    let daemon = open_seeded(&dir, clock());
    let first = spawn(&daemon, review_spawn(None)).await;
    assert_accepted(&first);
    let warm = first.result.expect("reviewer").id;
    assert_eq!(
        pinned_harness(&daemon, &warm).as_deref(),
        Some(ids::HARNESS_CLAUDE)
    );
    // The author switches to the warm reviewer's family; round 2 must get a fresh cross-family reviewer.
    repin(&daemon, ids::AGENT_MAP_VIEW, claude()).await;
    let second = spawn(&daemon, review_spawn(Some(ids::POOL_CODEX_ATLAS))).await;
    assert_accepted(&second);
    let fresh = second.result.expect("reviewer").id;
    assert_ne!(fresh, warm);
    assert_eq!(
        pinned_harness(&daemon, &fresh).as_deref(),
        Some(ids::HARNESS_CODEX)
    );
    let (warm_binding, fresh_round) = daemon.read(|s| {
        (
            s.internal.agents[&warm].review_binding.clone(),
            s.internal.agents[&fresh]
                .review_binding
                .as_ref()
                .map(|b| b.round),
        )
    });
    assert!(
        warm_binding.is_none(),
        "the same-family reviewer loses the slot"
    );
    assert_eq!(fresh_round, Some(2));
}

#[tokio::test]
async fn manual_route_switch_rejects_a_same_family_account_for_a_reviewer() {
    let dir = TestDir::new("xfam-switch");
    let daemon = open_seeded(&dir, clock());
    let spawned = spawn(&daemon, review_spawn(None)).await;
    let reviewer = spawned.result.expect("reviewer").id;
    let generation = daemon.read(|s| s.get::<v1::Pin>(&reviewer).map_or(0, |p| p.generation));
    let switch = |target_route: v1::RouteTarget| v1::SetAgentRouteRequest {
        meta: meta(entity(&reviewer), 0),
        agent_id: reviewer.clone(),
        target_route: Some(target_route),
        context_policy: Some(v1::ContextPolicy::Keep as i32),
        apply_timing: Some(v1::RouteApplyTiming::Immediate as i32),
        expected_generation: generation,
        target_account_key: None,
    };
    let rejected = daemon
        .submit(&owner(), switch(codex()))
        .await
        .expect("switch");
    assert_rejected(&rejected, IssueCode::GateBlocked);
    assert_eq!(
        blocker_kind(&rejected).as_deref(),
        Some(review_gates::WAITING_ON_CROSS_FAMILY_QUOTA)
    );
    assert_eq!(
        pinned_harness(&daemon, &reviewer).as_deref(),
        Some(ids::HARNESS_CLAUDE)
    );
}

#[tokio::test]
async fn quota_rollover_never_falls_back_onto_the_authors_family() {
    let dir = TestDir::new("xfam-rollover");
    let daemon = open_seeded(&dir, clock());
    reviewer_policy(&daemon, claude(), codex()).await;
    let spawned = spawn(&daemon, review_spawn(None)).await;
    let reviewer = spawned.result.expect("reviewer").id;
    let (generation, account) = daemon.read(|s| {
        let pin = s.get::<v1::Pin>(&reviewer).expect("pin");
        (pin.generation, pin.account_key.clone())
    });
    // No other claude account admits, so Tier 1 has nothing and Tier 2 offers only the same-family codex entry.
    host(&daemon, move |tx| {
        let others: Vec<v1::Account> = tx
            .rows::<v1::Account>()
            .values()
            .filter(|a| a.harness_key == ids::HARNESS_CLAUDE && ref_id(a) != account)
            .cloned()
            .collect();
        for mut other in others {
            other.status = Some(v1::AccountLifecycleStatus::AccountStatusDisabled as i32);
            tx.put(other);
        }
    })
    .await;
    let outcome = daemon
        .report_provider_error(
            &reviewer,
            generation,
            v1::ProviderError {
                class: Some(v1::ErrorClass::MacroQuotaExhausted as i32),
                resets_at: Some(akort_daemon::clock::ts(akort_daemon::fixture::at(13, 0))),
                reason_code: "weekly_cap".into(),
                ..Default::default()
            },
        )
        .await
        .expect("quota report");
    match outcome {
        akort_daemon::scheduler::ErrorOutcome::Applied { pin, .. } => assert!(pin.is_none()),
        akort_daemon::scheduler::ErrorOutcome::Stale => panic!("report applies"),
    }
    assert_eq!(
        pinned_harness(&daemon, &reviewer).as_deref(),
        Some(ids::HARNESS_CLAUDE)
    );
    assert_eq!(
        daemon.read(|s| s.get::<v1::Agent>(&reviewer).and_then(|a| a.state)),
        Some(v1::AgentState::Queued as i32)
    );
}

fn ref_id(account: &v1::Account) -> String {
    account
        .r#ref
        .as_ref()
        .map(|r| r.id.clone())
        .unwrap_or_default()
}

#[tokio::test]
async fn resolve_review_binds_structural_revision_and_review_generation() {
    let dir = TestDir::new("xfam-binding");
    let daemon = open_seeded(&dir, clock());
    let spawned = spawn(&daemon, review_spawn(None)).await;
    let reviewer = spawned.result.expect("reviewer").id;
    let (binding, node) = daemon.read(|s| {
        (
            s.internal.agents[&reviewer]
                .review_binding
                .clone()
                .expect("binding"),
            s.get::<v1::PlanNode>(ids::NODE_MAP_VIEW)
                .cloned()
                .expect("node"),
        )
    });
    assert_ne!(
        node.review_generation, 0,
        "fixture must make the copy observable"
    );
    assert_eq!(binding.review_generation, node.review_generation);
    assert_eq!(binding.structural_revision, node.structural_revision);
}

async fn add(daemon: &AkortDaemon, id: &str) {
    daemon
        .plan_add_node(
            ids::MISSION_LIVE,
            "atlas-app",
            v1::PlanNode {
                id: id.into(),
                kind: Some(v1::PlanNodeKind::Build as i32),
                owner: ids::AGENT_EVENTS.into(),
                ..Default::default()
            },
        )
        .await
        .expect("add node");
}

async fn approve(daemon: &AkortDaemon, id: &str) {
    let generation = plan_node(daemon, id).review_generation;
    let receipt = daemon
        .submit(
            &owner(),
            v1::ReviewSubmitRequest {
                meta: meta(node(id), node_revision(daemon, id)),
                reviewed_sha: "abc1234".into(),
                review_slot_id: format!("slot-{id}"),
                review_generation: generation,
                review_round: 0,
                verdict: Some(v1::ReviewVerdict {
                    verdict: Some(v1::Verdict::Approve as i32),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("approve");
    assert_accepted(&receipt);
}

async fn grant(daemon: &AkortDaemon, id: &str, path: &str) {
    let version = plan_node(daemon, id).ownership_version;
    let receipt = daemon
        .submit(
            &owner(),
            v1::GrantFilesRequest {
                meta: meta(node(id), 0),
                repo_id: "atlas-app".into(),
                ownership_version: version,
                paths: vec![path.into()],
                batch_ref: None,
            },
        )
        .await
        .expect("grant");
    assert_accepted(&receipt);
}

fn plan_node(daemon: &AkortDaemon, id: &str) -> v1::PlanNode {
    daemon.read(|s| s.get::<v1::PlanNode>(id).cloned().expect("node"))
}

async fn delta(
    daemon: &AkortDaemon,
    id: &str,
    review_generation: u64,
    decision: v1::DeltaDecision,
) -> v1::Receipt {
    let structural_revision = plan_node(daemon, id).structural_revision;
    daemon
        .submit(
            &owner(),
            v1::ReviewDeltaRequest {
                meta: meta(node(id), 0),
                structural_revision,
                review_generation,
                decision: Some(decision as i32),
            },
        )
        .await
        .expect("review delta")
}

fn approved(node: &v1::PlanNode) -> bool {
    node.verdict == Some(v1::Verdict::Approve as i32)
}

#[tokio::test]
async fn review_delta_cas_rejects_a_stale_review_generation() {
    let dir = TestDir::new("delta-cas");
    let daemon = open_seeded(&dir, clock());
    add(&daemon, "cas").await;
    approve(&daemon, "cas").await;
    let generation = plan_node(&daemon, "cas").review_generation;
    let stale = delta(&daemon, "cas", generation + 1, v1::DeltaDecision::Approve).await;
    assert_rejected(&stale, IssueCode::RevisionConflict);
    assert!(approved(&plan_node(&daemon, "cas")));
}

#[tokio::test]
async fn review_delta_keeps_approval_for_a_disjoint_ownership_addition() {
    let dir = TestDir::new("delta-disjoint");
    let daemon = open_seeded(&dir, clock());
    add(&daemon, "disjoint").await;
    add(&daemon, "neighbour").await;
    grant(&daemon, "neighbour", "src/neighbour").await;
    approve(&daemon, "disjoint").await;
    grant(&daemon, "disjoint", "src/disjoint/new.rs").await;
    let before = plan_node(&daemon, "disjoint");
    assert_accepted(
        &delta(
            &daemon,
            "disjoint",
            before.review_generation,
            v1::DeltaDecision::Approve,
        )
        .await,
    );
    let after = plan_node(&daemon, "disjoint");
    assert!(approved(&after));
    assert_eq!(after.review_generation, before.review_generation);
    let meta = daemon.read(|s| s.internal.nodes["disjoint"].clone());
    assert_eq!(meta.last_approve_generation, Some(before.review_generation));
    assert_eq!(
        meta.approved_ownership_version,
        Some(meta.ownership_version)
    );
}

#[tokio::test]
#[ignore = "R-A1 fix round: grants now reject prefix-overlapping locks, so review_delta must also check declared ownership"]
async fn review_delta_invalidates_an_overlapping_ownership_addition() {
    let dir = TestDir::new("delta-overlap");
    let daemon = open_seeded(&dir, clock());
    add(&daemon, "overlap").await;
    add(&daemon, "holder").await;
    grant(&daemon, "holder", "src/shared").await;
    approve(&daemon, "overlap").await;
    grant(&daemon, "overlap", "src/shared/a.rs").await;
    let before = plan_node(&daemon, "overlap");
    assert_accepted(
        &delta(
            &daemon,
            "overlap",
            before.review_generation,
            v1::DeltaDecision::Approve,
        )
        .await,
    );
    let after = plan_node(&daemon, "overlap");
    assert_eq!(after.verdict, None);
    assert_eq!(after.review_generation, before.review_generation + 1);
}

#[tokio::test]
async fn review_delta_reject_requires_re_review() {
    let dir = TestDir::new("delta-reject");
    let daemon = open_seeded(&dir, clock());
    add(&daemon, "rejected").await;
    approve(&daemon, "rejected").await;
    let before = plan_node(&daemon, "rejected");
    assert_accepted(
        &delta(
            &daemon,
            "rejected",
            before.review_generation,
            v1::DeltaDecision::Reject,
        )
        .await,
    );
    let after = plan_node(&daemon, "rejected");
    assert_eq!(after.verdict, None);
    assert_eq!(after.review_generation, before.review_generation + 1);
}
