//! Deterministic Atlas / Live courier tracking seed (`akortd --seed-atlas`): fixed IDs, timestamps and
//! counts shared with the Shadow parity scenario. Records are seeded once through ordinary writes.

use akort_proto::v1;
use akort_proto::v1::{
    AccountHealth, AccountLifecycleStatus, AgentState, CheckStatus, ErrorClass, HarnessConnection,
    PlanNodeKind, RouteEventKind, RouteExecutionMode,
};
use chrono::{DateTime, TimeZone, Utc};
use prost::Message;
use rusqlite::params;

use crate::clock::ts;
use crate::harness::{self, DiscoveredModel};
use crate::mission::refresh_mission;
use crate::remote::INFERENCE_SLOT_RESOURCE;
use crate::scheduler::DEFAULT_ACCOUNT_CAPACITY;
use crate::state::{
    AccountMeta, AgentMeta, Attestation, DaemonState, MissionMeta, NodeMeta, ResourceMeta,
    account_entity_key,
};
use crate::storage::Tx;

pub mod ids {
    pub const ENV_LOCAL: &str = "env-local";
    pub const ENV_STUDIO: &str = "env-studio";
    pub const PROJECT_ATLAS: &str = "project-atlas";
    pub const PROJECT_BEACON: &str = "project-beacon";
    pub const MISSION_LIVE_COURIER: &str = "mission-live-courier-tracking";
    pub const MISSION_SEARCH_RANKING: &str = "mission-search-ranking";
    pub const MISSION_ADDRESS_IMPORT: &str = "mission-address-import";
    pub const MISSION_USAGE_EXPORT: &str = "mission-usage-export";
    pub const AGENT_COORDINATOR: &str = "agent-coordinator";
    pub const AGENT_LOCATION_STREAM: &str = "agent-location-stream";
    pub const AGENT_CLIENT: &str = "agent-client";
    pub const AGENT_PR_WATCH: &str = "agent-pr-watch";
    pub const AGENT_EVENTS: &str = "agent-events";
    pub const AGENT_MAP_VIEW: &str = "agent-map-view";
    pub const AGENT_REPLAY_TESTS: &str = "agent-replay-tests";
    pub const AGENT_ROUTE_REPLAY: &str = "agent-route-replay";
    pub const AGENT_QUALITY: &str = "agent-quality";
    pub const AGENT_OFFLINE_SUITE: &str = "agent-offline-suite";
    pub const AGENT_ANDROID_TESTS: &str = "agent-android-tests";
    pub const AGENT_IOS_TESTS: &str = "agent-ios-tests";
    pub const WAVE_03: &str = "wave-03-live-updates";
    pub const SEAM_POSITION_EVENT: &str = "seam-position-event";
    pub const LANE_MAP_VIEW: &str = "lane-map-view";
    pub const LANE_LOCATION_STREAM: &str = "lane-location-stream";
    pub const HOTFIX_FALLBACK_MARKER: &str = "hotfix-fallback-marker";
    pub const BUILD_MOBILE_BUNDLE: &str = "build-mobile-bundle";
    pub const REVIEW_ROUTE_REPLAY: &str = "review-route-replay";
    pub const DECISION_REFRESH_INTERVAL: &str = "decision-refresh-interval";
    pub const MILESTONE_01: &str = "milestone-01";
    pub const PR_248: &str = "pr-atlas-app-248";
    pub const PR_193: &str = "pr-atlas-app-193";
    pub const PR_251: &str = "pr-atlas-app-251";
    pub const PR_92: &str = "pr-beacon-92";
    pub const HEAD_248: &str = "b21a4dc";
    pub const FINDING_RECONNECT_TIMER: &str = "finding-248-reconnect-timer";
    pub const FINDING_REPLAY_GPS: &str = "finding-248-replay-gps";
    pub const FINDING_STREAM_CONFLICT: &str = "finding-stream-file-conflict";
    pub const FINDING_RETRY_MARKER: &str = "finding-retry-last-marker";
    pub const FINDING_LABEL_PRECISION: &str = "finding-map-label-precision";
    pub const REQUEST_REFRESH_INTERVAL: &str = "request-refresh-interval";
    pub const REQUEST_MAP_SNAPSHOTS: &str = "request-map-snapshots";
    pub const POOL_CODEX_ATLAS: &str = "codex-atlas";
    pub const POOL_CLAUDE: &str = "claude-main";
    pub const POOL_ANTIGRAVITY: &str = "antigravity-main";
    pub const POOL_STUDIO_GPU: &str = "studio-gpu";
    pub const HARNESS_LOCAL_V1: &str = "local-v1-studio";
    pub const MODEL_QWEN: &str = "Qwen4-35B-A3B";
    pub const POLICY_RESEARCHER: &str = "policy-researcher";
    pub const ROLE_RESEARCHER: &str = "researcher";
    pub const WATCHER_PR: &str = "watcher-pr-watch";
}

use ids::*;

pub const ATLAS_AGENT_COUNT: usize = 126;

/// (id, title, role, state, execution environment, wave) for a Coordinator lead.
type LeadSeed<'a> = (
    &'a str,
    &'a str,
    &'a str,
    AgentState,
    &'a str,
    Option<&'a str>,
);
const GENERATED_AGENTS: usize = 114;

pub fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 5, hour, minute, 0)
        .single()
        .unwrap_or_default()
}

fn r(tx: &Tx, kind: &str, id: &str) -> Option<v1::Ref> {
    Some(tx.make_ref(kind, id, 1))
}

#[allow(clippy::too_many_arguments)]
fn agent(
    tx: &mut Tx,
    mission: &str,
    id: &str,
    parent: Option<&str>,
    title: &str,
    role: &str,
    state: AgentState,
    env: &str,
    wave: Option<&str>,
) {
    let record = v1::Agent {
        r#ref: r(tx, "agents", id),
        parent_id: parent.map(str::to_owned),
        thread_id: format!("thread-{id}"),
        title: title.to_owned(),
        role_key: role.to_owned(),
        state: Some(state as i32),
        overlay: None,
        pin_ref: None,
        stage_ref: r(tx, "stages", "guided"),
        child_count: 0,
        wave_id: wave.map(str::to_owned),
        execution_environment_id: env.to_owned(),
    };
    tx.put(record);
    tx.internal().agents.insert(
        id.to_owned(),
        AgentMeta {
            mission_id: mission.to_owned(),
            turn_id: format!("turn-{id}-1"),
            ..Default::default()
        },
    );
}

fn mission(tx: &mut Tx, id: &str, project: &str, root: &str, title: &str, owner_env: &str) {
    let record = v1::Mission {
        r#ref: r(tx, "missions", id),
        project_id: project.to_owned(),
        root_id: root.to_owned(),
        title: title.to_owned(),
        stage_ref: r(tx, "stages", "guided"),
        pause_phase: Some(v1::PausePhase::Live as i32),
        ..Default::default()
    };
    tx.put(record);
    tx.internal().missions.insert(
        id.to_owned(),
        MissionMeta {
            owner_epoch: 1,
            owner_environment_id: owner_env.to_owned(),
        },
    );
}

fn harness_row(tx: &mut Tx, key: &str, label: &str, adapter: &str, connection: HarnessConnection) {
    let mut record = harness::new_harness(tx, key, label, adapter, connection);
    if connection == HarnessConnection::Connected {
        record.handshake_verified = true;
        record.permission_reviewed = true;
    }
    tx.put(record);
}

#[allow(clippy::too_many_arguments)]
fn account(
    tx: &mut Tx,
    harness_key: &str,
    account_key: &str,
    label: &str,
    pool: &str,
    status: AccountLifecycleStatus,
    used: f64,
    resets_at: Option<DateTime<Utc>>,
) {
    let key = account_entity_key(harness_key, account_key);
    tx.put(v1::Account {
        r#ref: r(tx, "accounts", &key),
        harness_key: harness_key.to_owned(),
        label: label.to_owned(),
        health: Some(AccountHealth::Healthy as i32),
        resets_at: resets_at.map(ts),
        measured_at: Some(ts(at(10, 45))),
        status: Some(status as i32),
        ..Default::default()
    });
    tx.put(v1::QuotaWindow {
        r#ref: r(tx, "quotas", &format!("{key}/five-hour")),
        account_key: key.clone(),
        window_key: "five-hour".to_owned(),
        used_fraction: used,
        resets_at: resets_at.map(ts),
        measured_at: Some(ts(at(10, 45))),
    });
    tx.internal().accounts.insert(
        key,
        AccountMeta {
            pool_key: pool.to_owned(),
            account_key: account_key.to_owned(),
            aimd_window: DEFAULT_ACCOUNT_CAPACITY,
            aimd_capacity: DEFAULT_ACCOUNT_CAPACITY,
            ..Default::default()
        },
    );
}

fn pool(tx: &mut Tx, key: &str, harness_key: &str, label: &str, accounts: u64) {
    tx.put(v1::Pool {
        r#ref: r(tx, "pools", key),
        pool_key: key.to_owned(),
        harness_key: harness_key.to_owned(),
        label: label.to_owned(),
        account_count: accounts,
    });
}

fn route(
    env: &str,
    harness_key: &str,
    model: &str,
    pool: &str,
    mode: RouteExecutionMode,
) -> v1::RouteTarget {
    v1::RouteTarget {
        environment_id: env.to_owned(),
        harness_key: harness_key.to_owned(),
        model_key: model.to_owned(),
        pool_key: pool.to_owned(),
        effort_key: None,
        execution_mode: Some(mode as i32),
    }
}

fn pin(tx: &mut Tx, agent_id: &str, account_key: &str, generation: u64) {
    let codex = route(
        ENV_LOCAL,
        "codex",
        "gpt-5",
        POOL_CODEX_ATLAS,
        RouteExecutionMode::LocalExecution,
    );
    let record = v1::Pin {
        r#ref: Some(tx.make_ref("pins", agent_id, generation)),
        agent_id: agent_id.to_owned(),
        route: Some(codex),
        account_key: account_key.to_owned(),
        generation,
        checkpoint_ref: Some(tx.make_ref("checkpoints", &format!("{agent_id}@{generation}"), 1)),
        inference_slot_lease_id: None,
    };
    let pin_ref = record.r#ref.clone();
    tx.put(record);
    if let Some(mut agent) = tx.get::<v1::Agent>(agent_id).cloned() {
        agent.pin_ref = pin_ref;
        tx.put(agent);
    }
}

#[allow(clippy::too_many_arguments)]
fn route_event(
    tx: &mut Tx,
    id: &str,
    agent_id: &str,
    generation: u64,
    kind: RouteEventKind,
    from: Option<&str>,
    to: &str,
    cause: Option<ErrorClass>,
    when: DateTime<Utc>,
) {
    let codex = route(
        ENV_LOCAL,
        "codex",
        "gpt-5",
        POOL_CODEX_ATLAS,
        RouteExecutionMode::LocalExecution,
    );
    tx.put(v1::RouteEvent {
        r#ref: r(tx, "route_events", id),
        agent_id: agent_id.to_owned(),
        pin_generation: generation,
        kind: Some(kind as i32),
        from_route: from.map(|_| codex.clone()),
        to_route: Some(codex),
        from_account_key: from.unwrap_or_default().to_owned(),
        to_account_key: to.to_owned(),
        cause: cause.map(|c| c as i32),
        reason_code: if cause.is_some() {
            "tier1_pool_rollover".to_owned()
        } else {
            "launch".to_owned()
        },
        occurred_at: Some(ts(when)),
    });
}

#[allow(clippy::too_many_arguments)]
fn plan_node(
    tx: &mut Tx,
    id: &str,
    kind: PlanNodeKind,
    owner: &str,
    done: bool,
    reviewed_sha: Option<&str>,
    review_count: u64,
    attestation: Option<Attestation>,
) {
    let approved = reviewed_sha.is_some();
    tx.put(v1::PlanNode {
        id: id.to_owned(),
        revision: 1,
        kind: Some(kind as i32),
        structural_revision: 1,
        review_generation: 1,
        owner: owner.to_owned(),
        owned_files_ref: None,
        worktree_ref: Some(tx.make_ref("worktrees", &format!("atlas-app/{id}"), 1)),
        exclusive_resource: None,
        reviewed_sha: reviewed_sha.map(str::to_owned),
        verdict: approved.then_some(v1::Verdict::Approve as i32),
        review_count,
        review_slot_id: approved.then(|| format!("slot-{id}")),
        gate_ref: Some(tx.make_ref("lane_blockers", id, 0)),
    });
    tx.internal().nodes.insert(
        id.to_owned(),
        NodeMeta {
            mission_id: MISSION_LIVE_COURIER.to_owned(),
            done,
            repo_id: "atlas-app".to_owned(),
            attestation,
        },
    );
}

fn edge(tx: &mut Tx, from: &str, to: &str) {
    let id = format!("edge-{from}-{to}");
    tx.put(v1::Edge {
        r#ref: r(tx, "edges", &id),
        prerequisite_id: from.to_owned(),
        dependent_id: to.to_owned(),
        required_output: String::new(),
    });
}

#[allow(clippy::too_many_arguments)]
fn finding(
    tx: &mut Tx,
    id: &str,
    lane: &str,
    kind: Option<v1::FollowUpKind>,
    severity: Option<v1::Severity>,
    summary: &str,
    review_id: &str,
    evidence: &str,
) {
    tx.put(v1::Finding {
        r#ref: r(tx, "findings", id),
        lane_id: lane.to_owned(),
        review_id: review_id.to_owned(),
        reviewed_sha: HEAD_248.to_owned(),
        kind: kind.map(|k| k as i32),
        summary: summary.to_owned(),
        evidence_ref: r(tx, "evidence", evidence),
        severity: severity.map(|s| s as i32),
        state: Some(v1::FindingState::Open as i32),
        ..Default::default()
    });
}

#[allow(clippy::too_many_arguments)]
fn pull_request(
    tx: &mut Tx,
    id: &str,
    repo: &str,
    number: u64,
    lane: &str,
    branch: &str,
    head: &str,
    unresolved: u64,
) {
    tx.put(v1::PullRequest {
        r#ref: r(tx, "prs", id),
        forge_key: "github".to_owned(),
        repo_id: repo.to_owned(),
        number,
        lane_id: lane.to_owned(),
        base: "main".to_owned(),
        branch: branch.to_owned(),
        head_sha: head.to_owned(),
        checks_ref: r(tx, "pr_checks", id),
        unresolved_count: unresolved,
        queue_state: Some(v1::MergeQueueState::NotQueued as i32),
        gate_ref: Some(tx.make_ref("lane_blockers", lane, 0)),
    });
}

fn check(tx: &mut Tx, pr: &str, name: &str, head: &str, status: CheckStatus, log: Option<&str>) {
    let id = format!("{pr}:{name}");
    tx.put(v1::PrCheck {
        r#ref: r(tx, "pr_checks", &id),
        pr_id: pr.to_owned(),
        name: name.to_owned(),
        status: Some(status as i32),
        head_sha: head.to_owned(),
        log_ref: log.and_then(|l| r(tx, "logs", l)),
        completed_at: matches!(status, CheckStatus::Success | CheckStatus::Failure)
            .then(|| ts(at(10, 31))),
    });
}

/// Seeds the Atlas fixture once; later opens see `seeded_atlas` and leave live state alone.
pub fn seed(tx: &mut Tx) -> Result<(), crate::error::Rejection> {
    if tx.internal_ref().seeded_atlas {
        return Ok(());
    }
    let local = tx.env.to_owned();

    tx.put(v1::Environment {
        r#ref: r(tx, "environments", ENV_STUDIO),
        name: "Studio".to_owned(),
        route_ref: r(tx, "routes", &format!("route-{ENV_STUDIO}-tailscale")),
        last_contact: Some(ts(at(10, 49))),
        latency_ms: Some(18),
        active_roots: 1,
        ..Default::default()
    });
    for (kind, kind_key, address) in [
        (
            v1::ConnectionRouteKind::Tailscale,
            "tailscale",
            "studio.tailnet.ts.net",
        ),
        (v1::ConnectionRouteKind::Ssh, "ssh", "studio.local:22"),
    ] {
        tx.put(v1::ConnectionRoute {
            r#ref: r(tx, "routes", &format!("route-{ENV_STUDIO}-{kind_key}")),
            environment_id: ENV_STUDIO.to_owned(),
            kind: Some(kind as i32),
            address: address.to_owned(),
            preferred: kind_key == "tailscale",
            last_ok: Some(ts(at(10, 49))),
        });
    }
    tx.internal().resources.insert(
        INFERENCE_SLOT_RESOURCE.to_owned(),
        ResourceMeta {
            capacity: 4,
            ..Default::default()
        },
    );

    for (id, name) in [(PROJECT_ATLAS, "Atlas"), (PROJECT_BEACON, "Beacon")] {
        tx.put(v1::Project {
            r#ref: r(tx, "projects", id),
            name: name.to_owned(),
            workspace_ref: r(tx, "workspaces", id),
            created_at: Some(ts(at(8, 0))),
        });
    }
    mission(
        tx,
        MISSION_LIVE_COURIER,
        PROJECT_ATLAS,
        AGENT_COORDINATOR,
        "Live courier tracking",
        &local,
    );
    mission(
        tx,
        MISSION_SEARCH_RANKING,
        PROJECT_ATLAS,
        "agent-search-root",
        "Search ranking",
        &local,
    );
    mission(
        tx,
        MISSION_ADDRESS_IMPORT,
        PROJECT_ATLAS,
        "agent-address-root",
        "Address import",
        &local,
    );
    mission(
        tx,
        MISSION_USAGE_EXPORT,
        PROJECT_BEACON,
        "agent-usage-root",
        "Usage export",
        ENV_STUDIO,
    );

    let m = MISSION_LIVE_COURIER;
    use AgentState::*;
    agent(
        tx,
        m,
        AGENT_COORDINATOR,
        None,
        "Coordinator",
        "coordinator",
        Waiting,
        &local,
        None,
    );
    let leads: [LeadSeed<'_>; 7] = [
        (
            AGENT_LOCATION_STREAM,
            "Location stream",
            "lead",
            NeedsYou,
            &local,
            None,
        ),
        (AGENT_CLIENT, "Client", "lead", Waiting, &local, None),
        (AGENT_PR_WATCH, "PR watch", "watcher", Waiting, &local, None),
        (
            AGENT_EVENTS,
            "Events",
            "lead",
            Running,
            &local,
            Some(WAVE_03),
        ),
        (
            AGENT_MAP_VIEW,
            "Map view",
            "lead",
            Running,
            &local,
            Some(WAVE_03),
        ),
        (
            AGENT_REPLAY_TESTS,
            "Replay tests",
            "tester",
            Queued,
            ENV_STUDIO,
            None,
        ),
        (
            AGENT_ROUTE_REPLAY,
            "Route replay",
            "reviewer",
            Done,
            &local,
            Some(WAVE_03),
        ),
    ];
    for (id, title, role, state, env, wave) in leads {
        agent(
            tx,
            m,
            id,
            Some(AGENT_COORDINATOR),
            title,
            role,
            state,
            env,
            wave,
        );
    }
    agent(
        tx,
        m,
        AGENT_QUALITY,
        Some(AGENT_CLIENT),
        "Quality",
        "lead",
        Running,
        &local,
        None,
    );
    agent(
        tx,
        m,
        AGENT_OFFLINE_SUITE,
        Some(AGENT_QUALITY),
        "Offline suite",
        "tester",
        Running,
        &local,
        None,
    );
    agent(
        tx,
        m,
        AGENT_ANDROID_TESTS,
        Some(AGENT_QUALITY),
        "Android tests",
        "tester",
        Waiting,
        &local,
        None,
    );
    agent(
        tx,
        m,
        AGENT_IOS_TESTS,
        Some(AGENT_QUALITY),
        "iOS tests",
        "tester",
        Waiting,
        &local,
        None,
    );
    let parents = [
        AGENT_EVENTS,
        AGENT_MAP_VIEW,
        AGENT_LOCATION_STREAM,
        AGENT_ROUTE_REPLAY,
        AGENT_CLIENT,
        AGENT_QUALITY,
    ];
    for index in 0..GENERATED_AGENTS {
        let state = match index {
            0..14 => Running,
            14 => Waiting,
            _ => Done,
        };
        let wave = (15..18).contains(&index).then_some(WAVE_03);
        let id = format!("agent-atlas-{index:03}");
        agent(
            tx,
            m,
            &id,
            Some(parents[index % parents.len()]),
            &format!("Worker {index:03}"),
            "worker",
            state,
            &local,
            wave,
        );
    }
    let counts: Vec<(String, u64)> = {
        let mut counts = std::collections::BTreeMap::<String, u64>::new();
        for a in tx.rows::<v1::Agent>().values() {
            if let Some(parent) = &a.parent_id {
                *counts.entry(parent.clone()).or_default() += 1;
            }
        }
        counts.into_iter().collect()
    };
    for (parent, count) in counts {
        if let Some(mut record) = tx.get::<v1::Agent>(&parent).cloned() {
            record.child_count = count;
            tx.put(record);
        }
    }

    agent(
        tx,
        MISSION_SEARCH_RANKING,
        "agent-search-root",
        None,
        "Coordinator",
        "coordinator",
        Waiting,
        &local,
        None,
    );
    for i in 1..=4 {
        agent(
            tx,
            MISSION_SEARCH_RANKING,
            &format!("agent-search-{i}"),
            Some("agent-search-root"),
            &format!("Ranker {i}"),
            "lead",
            Running,
            &local,
            None,
        );
    }
    agent(
        tx,
        MISSION_ADDRESS_IMPORT,
        "agent-address-root",
        None,
        "Coordinator",
        "coordinator",
        Waiting,
        &local,
        None,
    );
    for i in 1..=2 {
        agent(
            tx,
            MISSION_ADDRESS_IMPORT,
            &format!("agent-address-{i}"),
            Some("agent-address-root"),
            &format!("Importer {i}"),
            "lead",
            Waiting,
            &local,
            None,
        );
    }
    agent(
        tx,
        MISSION_USAGE_EXPORT,
        "agent-usage-root",
        None,
        "Coordinator",
        "coordinator",
        Running,
        ENV_STUDIO,
        None,
    );
    agent(
        tx,
        MISSION_USAGE_EXPORT,
        "agent-usage-export",
        Some("agent-usage-root"),
        "Usage export",
        "lead",
        Running,
        ENV_STUDIO,
        None,
    );
    for (parent, count) in [
        ("agent-search-root", 4),
        ("agent-address-root", 2),
        ("agent-usage-root", 1),
    ] {
        if let Some(mut record) = tx.get::<v1::Agent>(parent).cloned() {
            record.child_count = count;
            tx.put(record);
        }
    }

    tx.put(v1::Wave {
        r#ref: r(tx, "waves", WAVE_03),
        parent_id: AGENT_COORDINATOR.to_owned(),
        generation: 3,
        rule: Some(v1::WaveRule::All as i32),
        members_ref: r(tx, "wave_members", WAVE_03),
        finished_count: 4,
        required_count: 6,
        wake_receipt: None,
    });
    for (id, title, turns) in [
        ("milestone-01-location-events", "01 Location events", 38),
        ("milestone-02-map-prototype", "02 Map prototype", 62),
    ] {
        tx.put(v1::Milestone {
            r#ref: r(tx, "tree_milestones", id),
            root_agent_id: AGENT_COORDINATOR.to_owned(),
            title: title.to_owned(),
            folded_count: turns,
            evidence_ref: r(tx, "evidence", id),
            folded_at: Some(ts(at(9, 30))),
        });
    }
    for (index, text) in [
        "Wire the courier ETA badge",
        "Re-run replay after reconnect fix",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("queue-coordinator-{}", index + 1);
        tx.put(v1::QueueItem {
            r#ref: r(tx, "queue", &id),
            thread_id: format!("thread-{AGENT_COORDINATOR}"),
            order_key: format!("{index:012}"),
            message_ref: r(tx, "messages", text),
            origin_device: "desktop".to_owned(),
            held: false,
            claim_id: None,
        });
    }
    tx.put(v1::UsageSample {
        r#ref: r(tx, "usage", "usage-coordinator-turn"),
        event_id: "usage-coordinator-turn".to_owned(),
        account_key: account_entity_key("codex", "team"),
        agent_id: AGENT_COORDINATOR.to_owned(),
        model_key: "gpt-5".to_owned(),
        input_tokens: 60_000,
        output_tokens: 110_000,
        cached_tokens: 1_070_000,
        cost_micros: Some(8_420_000),
        occurred_at: Some(ts(at(10, 48))),
    });

    tx.put(v1::OwnerRequest {
        r#ref: r(tx, "requests", REQUEST_REFRESH_INTERVAL),
        source_id: AGENT_LOCATION_STREAM.to_owned(),
        origin: Some(v1::RequestOrigin::OwnerEscalation as i32),
        route_ref: None,
        blocking: true,
        created_at: Some(ts(at(10, 40))),
        body: Some(v1::owner_request::Body::Decision(v1::DecisionBody {
            question: "How often should we refresh the map?".to_owned(),
            options: vec![
                v1::DecisionOption {
                    option_key: "every-5s".into(),
                    label: "Every 5s".into(),
                    recommended: true,
                },
                v1::DecisionOption {
                    option_key: "every-15s".into(),
                    label: "Every 15s".into(),
                    recommended: false,
                },
                v1::DecisionOption {
                    option_key: "custom".into(),
                    label: "Custom".into(),
                    recommended: false,
                },
            ],
        })),
        resolution: None,
    });
    tx.put(v1::OwnerRequest {
        r#ref: r(tx, "requests", REQUEST_MAP_SNAPSHOTS),
        source_id: AGENT_REPLAY_TESTS.to_owned(),
        origin: Some(v1::RequestOrigin::OwnerEscalation as i32),
        route_ref: None,
        blocking: false,
        created_at: Some(ts(at(10, 44))),
        body: Some(v1::owner_request::Body::Approval(v1::ApprovalBody {
            kind: Some(v1::ApprovalKind::Tool as i32),
            summary: "Allow map snapshots?".to_owned(),
            detail_ref: None,
        })),
        resolution: None,
    });

    seed_routing(tx, &local);
    seed_plan(tx)?;
    tx.put(v1::Watcher {
        r#ref: r(tx, "watchers", WATCHER_PR),
        rule_ref: r(tx, "watcher_rules", "prs-248-193-251-every-30m"),
        root_id: AGENT_COORDINATOR.to_owned(),
        enabled: true,
        last_run_at: Some(ts(at(10, 30))),
    });

    for mission_id in [
        MISSION_LIVE_COURIER,
        MISSION_SEARCH_RANKING,
        MISSION_ADDRESS_IMPORT,
        MISSION_USAGE_EXPORT,
    ] {
        refresh_mission(tx, mission_id);
    }
    tx.internal().seeded_atlas = true;
    Ok(())
}

fn seed_routing(tx: &mut Tx, local: &str) {
    use HarnessConnection::{Available, Connected, Disabled};
    let connected = [
        ("claude", "Claude", "claude"),
        ("antigravity", "Antigravity", "antigravity"),
        ("opencode", "OpenCode", "opencode"),
        ("codex", "Codex", "codex"),
        ("lab-runner", "Lab runner", "acp"),
        ("docs-bot", "Docs bot", "acp"),
        (HARNESS_LOCAL_V1, "Local /v1 (vLLM · Studio)", "local-v1"),
    ];
    for (key, label, adapter) in connected {
        harness_row(tx, key, label, adapter, Connected);
    }
    for (key, label) in [
        ("cursor", "Cursor"),
        ("grok", "Grok"),
        ("kiro", "Kiro"),
        ("muse-code", "Muse Code"),
    ] {
        harness_row(tx, key, label, key, Available);
    }
    for index in 1..=5 {
        harness_row(
            tx,
            &format!("sample-{index:02}"),
            &format!("Sample adapter {index:02}"),
            "generic",
            Available,
        );
    }
    harness_row(tx, "pi", "Pi", "pi", Disabled);

    for (harness_key, model_key, label, host) in [
        ("claude", "claude-opus", "Claude Opus", local),
        ("codex", "gpt-5", "GPT-5", local),
        ("antigravity", "neon", "Neon", local),
        (HARNESS_LOCAL_V1, MODEL_QWEN, "Qwen4-35B-A3B", ENV_STUDIO),
    ] {
        let _ = harness::install_models(
            tx,
            harness_key,
            host,
            &[DiscoveredModel {
                model_key: model_key.to_owned(),
                label: label.to_owned(),
            }],
        );
    }

    pool(tx, POOL_CODEX_ATLAS, "codex", "Codex Atlas", 3);
    pool(tx, POOL_CLAUDE, "claude", "Claude", 2);
    pool(tx, POOL_ANTIGRAVITY, "antigravity", "Antigravity", 1);
    pool(tx, POOL_STUDIO_GPU, HARNESS_LOCAL_V1, "Studio GPU", 1);
    use AccountLifecycleStatus::{
        AccountStatusActive as Active, AccountStatusCooldown as Cooldown,
    };
    account(
        tx,
        "codex",
        "north",
        "North",
        POOL_CODEX_ATLAS,
        Active,
        0.38,
        None,
    );
    account(
        tx,
        "codex",
        "team",
        "Team",
        POOL_CODEX_ATLAS,
        Active,
        0.62,
        None,
    );
    account(
        tx,
        "codex",
        "studio",
        "Studio",
        POOL_CODEX_ATLAS,
        Cooldown,
        1.0,
        Some(at(13, 0)),
    );
    account(
        tx,
        "claude",
        "team",
        "Team",
        POOL_CLAUDE,
        Active,
        0.20,
        None,
    );
    account(
        tx,
        "claude",
        "personal",
        "Personal",
        POOL_CLAUDE,
        Active,
        0.45,
        None,
    );
    account(
        tx,
        "antigravity",
        "main",
        "Main",
        POOL_ANTIGRAVITY,
        Active,
        0.10,
        None,
    );
    account(
        tx,
        HARNESS_LOCAL_V1,
        "studio-gpu",
        "Studio GPU",
        POOL_STUDIO_GPU,
        Active,
        0.0,
        None,
    );
    let gpu = account_entity_key(HARNESS_LOCAL_V1, "studio-gpu");
    if let Some(mut record) = tx.get::<v1::Account>(&gpu).cloned() {
        record.slots_used = Some(3);
        record.slots_total = Some(4);
        record.cache_rate = Some(0.89);
        tx.put(record);
    }
    for (harness_key, count) in [
        ("codex", 3),
        ("claude", 2),
        ("antigravity", 1),
        (HARNESS_LOCAL_V1, 1),
    ] {
        if let Some(mut record) = tx.get::<v1::Harness>(harness_key).cloned() {
            record.account_count = count;
            tx.put(record);
        }
    }

    let north = [
        AGENT_LOCATION_STREAM,
        AGENT_CLIENT,
        AGENT_EVENTS,
        AGENT_QUALITY,
        AGENT_OFFLINE_SUITE,
        "agent-atlas-000",
        "agent-atlas-001",
    ];
    let team = [
        AGENT_COORDINATOR,
        AGENT_PR_WATCH,
        AGENT_REPLAY_TESTS,
        AGENT_ANDROID_TESTS,
        AGENT_IOS_TESTS,
        "agent-atlas-002",
    ];
    for (index, agent_id) in north.iter().enumerate() {
        pin(tx, agent_id, "north", 1);
        route_event(
            tx,
            &format!("route-event-north-{index:02}"),
            agent_id,
            1,
            RouteEventKind::Pinned,
            None,
            "north",
            None,
            at(9, 0),
        );
    }
    for (index, agent_id) in team.iter().enumerate() {
        pin(tx, agent_id, "team", 1);
        route_event(
            tx,
            &format!("route-event-team-{index:02}"),
            agent_id,
            1,
            RouteEventKind::Pinned,
            None,
            "team",
            None,
            at(9, 0),
        );
    }
    route_event(
        tx,
        "route-event-map-view-01",
        AGENT_MAP_VIEW,
        1,
        RouteEventKind::Pinned,
        None,
        "studio",
        None,
        at(9, 5),
    );
    pin(tx, AGENT_MAP_VIEW, "north", 2);
    route_event(
        tx,
        "route-event-map-view-02",
        AGENT_MAP_VIEW,
        2,
        RouteEventKind::Rollover,
        Some("studio"),
        "north",
        Some(ErrorClass::MacroQuotaExhausted),
        at(10, 42),
    );

    tx.put(v1::Role {
        r#ref: r(tx, "roles", ROLE_RESEARCHER),
        role_key: ROLE_RESEARCHER.to_owned(),
        label: "Researcher".to_owned(),
        config_ref: None,
    });
    let chain_id = format!("chain-{POLICY_RESEARCHER}");
    tx.put(v1::FallbackPolicy {
        r#ref: r(tx, "policies", POLICY_RESEARCHER),
        scope: Some(v1::fallback_policy::Scope::RoleKey(
            ROLE_RESEARCHER.to_owned(),
        )),
        primary: Some(route(
            local,
            "claude",
            "claude-opus",
            POOL_CLAUDE,
            RouteExecutionMode::LocalExecution,
        )),
        chain: Some(v1::FallbackChain {
            r#ref: r(tx, "fallback_chains", &chain_id),
            entry_count: 3,
        }),
        trigger: Some(v1::FallbackTrigger {
            on_macro_quota: true,
            on_provider_outage_after_secs: Some(300),
            on_model_error: true,
            on_offline_use_local: true,
        }),
        failback: Some(v1::FailbackPolicy::FailbackNewAgentsImmediately as i32),
    });
    let entries = [
        route(
            local,
            "codex",
            "gpt-5",
            POOL_CODEX_ATLAS,
            RouteExecutionMode::LocalExecution,
        ),
        route(
            local,
            "antigravity",
            "neon",
            POOL_ANTIGRAVITY,
            RouteExecutionMode::LocalExecution,
        ),
        route(
            ENV_STUDIO,
            HARNESS_LOCAL_V1,
            MODEL_QWEN,
            POOL_STUDIO_GPU,
            RouteExecutionMode::RemoteInferenceLocalExecution,
        ),
    ];
    for (index, target) in entries.into_iter().enumerate() {
        let ordinal = index as u64 + 1;
        tx.put(v1::FallbackEntry {
            r#ref: r(tx, "fallback_entries", &format!("{chain_id}/{ordinal:06}")),
            ordinal,
            route: Some(target),
            trigger_override: None,
        });
    }
}

fn seed_plan(tx: &mut Tx) -> Result<(), crate::error::Rejection> {
    let passed = |head: &str| {
        Some(Attestation {
            head_sha: head.to_owned(),
            baseline_id: "baseline-main".to_owned(),
            passed: Some(true),
        })
    };
    plan_node(
        tx,
        SEAM_POSITION_EVENT,
        PlanNodeKind::Seam,
        AGENT_EVENTS,
        true,
        None,
        0,
        None,
    );
    plan_node(
        tx,
        LANE_MAP_VIEW,
        PlanNodeKind::Lane,
        AGENT_MAP_VIEW,
        false,
        Some(HEAD_248),
        2,
        passed(HEAD_248),
    );
    plan_node(
        tx,
        LANE_LOCATION_STREAM,
        PlanNodeKind::Lane,
        AGENT_LOCATION_STREAM,
        false,
        None,
        0,
        None,
    );
    plan_node(
        tx,
        HOTFIX_FALLBACK_MARKER,
        PlanNodeKind::Hotfix,
        AGENT_CLIENT,
        false,
        None,
        0,
        None,
    );
    plan_node(
        tx,
        BUILD_MOBILE_BUNDLE,
        PlanNodeKind::Build,
        AGENT_QUALITY,
        false,
        None,
        0,
        None,
    );
    plan_node(
        tx,
        REVIEW_ROUTE_REPLAY,
        PlanNodeKind::Review,
        AGENT_ROUTE_REPLAY,
        true,
        None,
        0,
        None,
    );
    plan_node(
        tx,
        DECISION_REFRESH_INTERVAL,
        PlanNodeKind::Decision,
        AGENT_LOCATION_STREAM,
        false,
        None,
        0,
        None,
    );
    tx.internal()
        .review_slots
        .insert(format!("slot-{LANE_MAP_VIEW}"), 2);
    edge(tx, SEAM_POSITION_EVENT, LANE_MAP_VIEW);
    edge(tx, SEAM_POSITION_EVENT, LANE_LOCATION_STREAM);
    edge(tx, LANE_MAP_VIEW, BUILD_MOBILE_BUNDLE);
    edge(tx, DECISION_REFRESH_INTERVAL, LANE_LOCATION_STREAM);

    tx.put(v1::FileLock {
        r#ref: r(tx, "file_locks", "atlas-app:src/delivery/stream.rs"),
        repo_id: "atlas-app".to_owned(),
        canonical_path: "src/delivery/stream.rs".to_owned(),
        holder_lane_id: LANE_LOCATION_STREAM.to_owned(),
        ownership_version: 1,
        grant_ref: r(tx, "grants", "grant-location-stream"),
        acquired_at: Some(ts(at(9, 40))),
    });

    let review = format!("review-{LANE_MAP_VIEW}-2");
    use v1::{FollowUpKind, Severity};
    finding(
        tx,
        FINDING_RECONNECT_TIMER,
        LANE_MAP_VIEW,
        Some(FollowUpKind::CorrectnessEdge),
        None,
        "Guard reconnect timer against double-schedule on rapid flap",
        &review,
        "src/delivery/map.rs#L87-L89",
    );
    finding(
        tx,
        FINDING_REPLAY_GPS,
        LANE_MAP_VIEW,
        Some(FollowUpKind::TestGap),
        None,
        "Add replay test for out-of-order GPS batch after reconnect",
        &review,
        "tests/replay.rs#L184",
    );
    finding(
        tx,
        FINDING_STREAM_CONFLICT,
        LANE_LOCATION_STREAM,
        None,
        Some(Severity::P0),
        "Stream file conflict",
        "review-lane-location-stream-1",
        "src/delivery/stream.rs",
    );
    finding(
        tx,
        FINDING_RETRY_MARKER,
        LANE_LOCATION_STREAM,
        None,
        Some(Severity::P1),
        "Retry loses last marker",
        "review-lane-location-stream-1",
        "src/delivery/retry.rs",
    );
    finding(
        tx,
        FINDING_LABEL_PRECISION,
        LANE_LOCATION_STREAM,
        None,
        Some(Severity::P2),
        "Map label precision",
        "review-lane-location-stream-1",
        "src/delivery/label.rs",
    );

    pull_request(
        tx,
        PR_248,
        "atlas-app",
        248,
        LANE_MAP_VIEW,
        "feat/live-map",
        HEAD_248,
        2,
    );
    for name in [
        "build",
        "lint",
        "typecheck",
        "unit",
        "android",
        "ios",
        "e2e",
    ] {
        check(tx, PR_248, name, HEAD_248, CheckStatus::Success, None);
    }
    check(
        tx,
        PR_248,
        "replay_keeps_marker",
        HEAD_248,
        CheckStatus::Failure,
        Some("tests/replay.rs:184"),
    );
    pull_request(
        tx,
        PR_193,
        "atlas-app",
        193,
        "lane-map-tiles",
        "feat/map-tiles",
        "c4e19a0",
        1,
    );
    check(tx, PR_193, "build", "c4e19a0", CheckStatus::Success, None);
    pull_request(
        tx,
        PR_251,
        "atlas-app",
        251,
        "lane-offline-banner",
        "feat/offline-banner",
        "9f03b7e",
        0,
    );
    for name in ["build", "unit"] {
        check(tx, PR_251, name, "9f03b7e", CheckStatus::Success, None);
    }
    pull_request(
        tx,
        PR_92,
        "beacon",
        92,
        "lane-usage-export",
        "feat/usage-export",
        "5d2a8e1",
        0,
    );
    check(
        tx,
        PR_92,
        "export::tests::preserves_local_day",
        "5d2a8e1",
        CheckStatus::Running,
        Some("src/export.rs:216"),
    );

    tx.put(v1::MilestoneSummary {
        r#ref: r(tx, "milestones", MILESTONE_01),
        title: "Milestone 01".to_owned(),
        boundary_node_id: MILESTONE_01.to_owned(),
        archived_count: 18,
        live_blocker_count: 0,
        evidence_ref: r(tx, "archived_plan_nodes", MILESTONE_01),
        compacted_at: Some(ts(at(9, 45))),
    });
    for ordinal in 0..18u64 {
        let node_id = format!("milestone-01-node-{ordinal:02}");
        let archived = v1::ArchivedNode {
            r#ref: Some(tx.make_ref("archived_plan_nodes", &node_id, 3)),
            milestone_id: MILESTONE_01.to_owned(),
            node_id: node_id.clone(),
            range_ordinal: ordinal,
            final_revision: 3,
            kind: Some(PlanNodeKind::Lane as i32),
            reviewed_sha: format!("a{ordinal:06x}"),
            evidence_ref: r(tx, "evidence", &node_id),
        };
        tx.sql
            .execute(
                "INSERT OR IGNORE INTO archived_plan_nodes (mission_id, node_id, milestone_id, range_ordinal, final_revision, body, archived_cursor)
                 VALUES (?1, ?2, ?3, ?4, 3, ?5, ?6)",
                params![MISSION_LIVE_COURIER, node_id, MILESTONE_01, ordinal as i64, archived.encode_to_vec(), tx.next_cursor as i64],
            )
            .map_err(|_| crate::error::issue(v1::IssueCode::Unsupported))?;
    }
    Ok(())
}

impl DaemonState {
    /// The Atlas initial cut as a detached in-memory projection (no daemon, no files).
    pub fn seeded_atlas() -> Result<DaemonState, crate::DaemonError> {
        let mut state = DaemonState::default();
        crate::storage::run_detached(&mut state, ENV_LOCAL, at(10, 50), |tx| {
            crate::remote::register_self(tx, "Local")?;
            seed(tx)
        })?
        .map_err(|issue| crate::DaemonError::Invalid(format!("atlas seed rejected: {issue:?}")))?;
        Ok(state)
    }
}
