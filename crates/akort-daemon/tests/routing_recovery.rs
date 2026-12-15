mod common;

use akort_daemon::AkortDaemon;
use akort_daemon::clock::ts;
use akort_daemon::fixture::ids;
use akort_daemon::harness::{ProviderSignal, QuotaWindowKind, classify};
use akort_daemon::scheduler::{ErrorOutcome, Reaction};
use akort_daemon::v1;
use akort_daemon::v1::ErrorClass;
use chrono::Duration;
use common::*;

const PINNED_NORTH: &str = "agent-w001";

async fn spawn(daemon: &AkortDaemon, role: &str, pool: Option<&str>) -> String {
    let receipt = daemon
        .submit(
            &owner(),
            v1::SpawnRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                parent_id: ids::AGENT_COORDINATOR.into(),
                role_key: role.into(),
                stages_ref: Some(v1::Ref {
                    kind: "stages".into(),
                    id: "guided".into(),
                    ..Default::default()
                }),
                route_ref: pool.map(|p| v1::Ref {
                    kind: "pools".into(),
                    id: p.into(),
                    ..Default::default()
                }),
                wave_id: None,
                expected_wave_generation: None,
                stages: Vec::new(),
                ..Default::default()
            },
        )
        .await
        .expect("spawn");
    assert_accepted(&receipt);
    receipt.result.expect("agent").id
}

fn pin(daemon: &AkortDaemon, agent: &str) -> v1::Pin {
    daemon
        .read(|s| s.get::<v1::Pin>(agent).cloned())
        .expect("pin")
}

fn route_of(pin: &v1::Pin) -> (String, String, u64) {
    let harness = pin
        .route
        .as_ref()
        .map(|r| r.harness_key.clone())
        .unwrap_or_default();
    (harness, pin.account_key.clone(), pin.generation)
}

fn error(
    class: ErrorClass,
    retry_after_ms: Option<u64>,
    resets_at: Option<chrono::DateTime<chrono::Utc>>,
) -> v1::ProviderError {
    v1::ProviderError {
        class: Some(class as i32),
        retry_after_ms,
        resets_at: resets_at.map(ts),
        route_ref: None,
        diagnostic_ref: None,
        reason_code: format!("{class:?}"),
    }
}

async fn report(daemon: &AkortDaemon, agent: &str, error: v1::ProviderError) -> ErrorOutcome {
    let generation = pin(daemon, agent).generation;
    daemon
        .report_provider_error(agent, generation, error)
        .await
        .expect("report")
}

fn reaction(outcome: &ErrorOutcome) -> Reaction {
    match outcome {
        ErrorOutcome::Applied { reaction, .. } => *reaction,
        ErrorOutcome::Stale => panic!("unexpected stale report"),
    }
}

fn overlay_attempt(daemon: &AkortDaemon, agent: &str) -> Option<u32> {
    daemon.read(|s| {
        s.get::<v1::Agent>(agent)
            .and_then(|a| a.overlay.as_ref().map(|o| o.attempt))
    })
}

fn agent_state(daemon: &AkortDaemon, agent: &str) -> Option<i32> {
    daemon.read(|s| s.get::<v1::Agent>(agent).and_then(|a| a.state))
}

#[test]
fn classifier_maps_signals_to_exactly_one_class() {
    let at = |status: u16| ProviderSignal {
        http_status: Some(status),
        ..Default::default()
    };
    assert_eq!(
        classify(&ProviderSignal {
            network_failure: true,
            ..Default::default()
        }),
        ErrorClass::TransientNetwork
    );
    assert_eq!(classify(&at(503)), ErrorClass::ProviderOutage);
    assert_eq!(classify(&at(529)), ErrorClass::ProviderOutage);
    assert_eq!(classify(&at(429)), ErrorClass::MicroRateLimit);
    let five_hour_without_reset = ProviderSignal {
        http_status: Some(429),
        quota_window: Some(QuotaWindowKind::FiveHour),
        ..Default::default()
    };
    assert_eq!(
        classify(&five_hour_without_reset),
        ErrorClass::MicroRateLimit,
        "missing telemetry never cools"
    );
    let weekly = ProviderSignal {
        resets_at: Some(chrono::Utc::now()),
        quota_window: Some(QuotaWindowKind::Weekly),
        ..five_hour_without_reset
    };
    assert_eq!(classify(&weekly), ErrorClass::MacroQuotaExhausted);
    assert_eq!(
        classify(&ProviderSignal {
            session_missing: true,
            ..Default::default()
        }),
        ErrorClass::SessionLost
    );
    assert_eq!(
        classify(&ProviderSignal {
            credential_rejected: true,
            http_status: Some(503),
            ..Default::default()
        }),
        ErrorClass::FatalConfig
    );
    assert_eq!(classify(&at(401)), ErrorClass::FatalConfig);
}

#[tokio::test]
async fn reactions_keep_pins_and_isolate_aimd_to_new_launches() {
    let dir = TestDir::new("reactions");
    let clock = clock();
    let daemon = open_seeded(&dir, clock.clone());

    // Transient network: Reconnecting overlay on the same pin; state and counts unchanged.
    let before = route_of(&pin(&daemon, PINNED_NORTH));
    let outcome = report(
        &daemon,
        PINNED_NORTH,
        error(ErrorClass::TransientNetwork, None, None),
    )
    .await;
    assert_eq!(reaction(&outcome), Reaction::Reconnecting);
    assert_eq!(route_of(&pin(&daemon, PINNED_NORTH)), before);
    assert_eq!(overlay_attempt(&daemon, PINNED_NORTH), Some(1));
    report(
        &daemon,
        PINNED_NORTH,
        error(ErrorClass::TransientNetwork, None, None),
    )
    .await;
    assert_eq!(
        overlay_attempt(&daemon, PINNED_NORTH),
        Some(2),
        "attempt counter, no [failed] cascade"
    );
    assert_eq!(
        agent_state(&daemon, PINNED_NORTH),
        Some(v1::AgentState::Running as i32)
    );
    assert_eq!(
        agent_state(&daemon, ids::AGENT_COORDINATOR),
        Some(v1::AgentState::Waiting as i32)
    );
    let requests = daemon.read(|s| s.tables.requests.len());

    // Burst 429 on north: pin retained, AIMD halves north's admission window only.
    let events_pin = route_of(&pin(&daemon, ids::AGENT_EVENTS));
    let outcome = report(
        &daemon,
        ids::AGENT_EVENTS,
        error(ErrorClass::MicroRateLimit, Some(30_000), None),
    )
    .await;
    assert_eq!(reaction(&outcome), Reaction::ThrottleNewLaunches);
    assert_eq!(route_of(&pin(&daemon, ids::AGENT_EVENTS)), events_pin);
    let windows = daemon.read(|s| {
        (
            s.internal
                .accounts
                .get(ids::ACCOUNT_NORTH)
                .map(|m| m.aimd_window),
            s.internal
                .accounts
                .get(ids::ACCOUNT_CODEX_TEAM)
                .map(|m| m.aimd_window),
        )
    });
    assert_eq!(windows, (Some(4), Some(8)));
    let launched = spawn(&daemon, "worker", Some(ids::POOL_CODEX_ATLAS)).await;
    assert_eq!(
        pin(&daemon, &launched).account_key,
        ids::ACCOUNT_CODEX_TEAM,
        "north admits no new launch during retry_after"
    );
    clock.advance(Duration::seconds(31));
    let grown = daemon
        .advance_congestion_window(ids::ACCOUNT_NORTH)
        .await
        .expect("grow");
    assert_eq!(grown, 5);
    let launched = spawn(&daemon, "worker", Some(ids::POOL_CODEX_ATLAS)).await;
    assert_eq!(pin(&daemon, &launched).account_key, ids::ACCOUNT_NORTH);

    // Green edge clears overlays without moving pins.
    daemon
        .report_green(ids::ACCOUNT_NORTH)
        .await
        .expect("green");
    assert_eq!(overlay_attempt(&daemon, PINNED_NORTH), None);
    assert_eq!(overlay_attempt(&daemon, ids::AGENT_EVENTS), None);

    // Session lost: reattach intent on the original pin.
    let outcome = report(
        &daemon,
        PINNED_NORTH,
        error(ErrorClass::SessionLost, None, None),
    )
    .await;
    assert_eq!(reaction(&outcome), Reaction::Reattach);
    assert_eq!(route_of(&pin(&daemon, PINNED_NORTH)), before);
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM outbox WHERE kind = 'reattach'"
        ),
        1
    );

    // Fatal config: the only "not accepted"; nothing moves.
    let outcome = report(
        &daemon,
        PINNED_NORTH,
        error(ErrorClass::FatalConfig, None, None),
    )
    .await;
    assert_eq!(reaction(&outcome), Reaction::NotAccepted);
    assert_eq!(route_of(&pin(&daemon, PINNED_NORTH)), before);

    // Macro exhaustion on north: Map view rolls to team exactly once despite a racing duplicate.
    let resets = clock.now_plus(60);
    let map_gen = pin(&daemon, ids::AGENT_MAP_VIEW).generation;
    let first = daemon
        .report_provider_error(
            ids::AGENT_MAP_VIEW,
            map_gen,
            error(ErrorClass::MacroQuotaExhausted, None, Some(resets)),
        )
        .await
        .expect("macro");
    let duplicate = daemon
        .report_provider_error(
            ids::AGENT_MAP_VIEW,
            map_gen,
            error(ErrorClass::MacroQuotaExhausted, None, Some(resets)),
        )
        .await
        .expect("duplicate");
    assert_eq!(reaction(&first), Reaction::CooldownAndRollover);
    assert_eq!(duplicate, ErrorOutcome::Stale);
    assert_eq!(
        route_of(&pin(&daemon, ids::AGENT_MAP_VIEW)),
        ("codex".into(), ids::ACCOUNT_CODEX_TEAM.into(), map_gen + 1)
    );
    let north_status = daemon.read(|s| {
        s.get::<v1::Account>(ids::ACCOUNT_NORTH)
            .and_then(|a| a.status)
    });
    assert_eq!(
        north_status,
        Some(v1::AccountLifecycleStatus::AccountStatusCooldown as i32)
    );
    assert_eq!(
        daemon.read(|s| s.tables.requests.len()),
        requests,
        "no new Needs you item"
    );
}

trait NowPlus {
    fn now_plus(&self, secs: i64) -> chrono::DateTime<chrono::Utc>;
}

impl NowPlus for akort_daemon::clock::ManualClock {
    fn now_plus(&self, secs: i64) -> chrono::DateTime<chrono::Utc> {
        use akort_daemon::clock::Clock;
        self.now() + Duration::seconds(secs)
    }
}

async fn set_failback(daemon: &AkortDaemon, mode: v1::FailbackPolicy) {
    let mut policy = daemon
        .read(|s| s.get::<v1::FallbackPolicy>(POLICY_PROBE).cloned())
        .expect("policy");
    let revision = policy
        .r#ref
        .as_ref()
        .map(|r| r.revision)
        .unwrap_or_default();
    policy.failback = Some(mode as i32);
    let receipt = daemon
        .submit(
            &owner(),
            v1::SetFallbackPolicyRequest {
                meta: meta(local(), revision),
                policy: Some(policy),
                entries_ref: None,
            },
        )
        .await
        .expect("set policy");
    assert_accepted(&receipt);
}

async fn cool(
    daemon: &AkortDaemon,
    clock: &akort_daemon::clock::ManualClock,
    agent: &str,
) -> ErrorOutcome {
    report(
        daemon,
        agent,
        error(
            ErrorClass::MacroQuotaExhausted,
            None,
            Some(clock.now_plus(60)),
        ),
    )
    .await
}

#[tokio::test]
async fn tier1_tier2_and_three_failback_modes() {
    let dir = TestDir::new("failback");
    let clock = clock();
    let daemon = open_seeded(&dir, clock.clone());
    install_probe_policy(&daemon).await;
    let a = spawn(&daemon, ids::ROLE_PROBE, None).await;
    assert_eq!(
        route_of(&pin(&daemon, &a)),
        ("claude".into(), ids::ACCOUNT_CLAUDE_MAX.into(), 1)
    );

    // Sustained outage below the threshold keeps the pin; crossing it rolls to the other Claude account.
    let outage = error(ErrorClass::ProviderOutage, None, None);
    assert_eq!(
        reaction(&report(&daemon, &a, outage.clone()).await),
        Reaction::Reconnecting
    );
    assert_eq!(route_of(&pin(&daemon, &a)).2, 1);
    clock.advance(Duration::seconds(301));
    report(&daemon, &a, outage).await;
    assert_eq!(
        route_of(&pin(&daemon, &a)),
        ("claude".into(), ids::ACCOUNT_CLAUDE_TEAM.into(), 2)
    );

    // Exhaust both Claude profiles: Tier 1 has nothing left, Tier 2 moves to Codex GPT-5 [North].
    cool(&daemon, &clock, &a).await;
    assert_eq!(
        route_of(&pin(&daemon, &a)),
        ("claude".into(), ids::ACCOUNT_CLAUDE_MAX.into(), 3)
    );
    cool(&daemon, &clock, &a).await;
    assert_eq!(
        route_of(&pin(&daemon, &a)),
        ("codex".into(), ids::ACCOUNT_NORTH.into(), 4)
    );
    let b = spawn(&daemon, ids::ROLE_PROBE, None).await;
    assert_eq!(
        route_of(&pin(&daemon, &b)).0,
        "codex",
        "new launches follow the active fallback"
    );

    // FAILBACK_NEW_AGENTS_IMMEDIATELY: primary green routes new launches back, active pins stay.
    clock.advance(Duration::seconds(120));
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("green");
    assert_eq!(
        route_of(&pin(&daemon, &a)),
        ("codex".into(), ids::ACCOUNT_NORTH.into(), 4)
    );
    let c = spawn(&daemon, ids::ROLE_PROBE, None).await;
    assert_eq!(
        route_of(&pin(&daemon, &c)),
        ("claude".into(), ids::ACCOUNT_CLAUDE_MAX.into(), 1)
    );

    // FAILBACK_NEXT_TURN: the fallback pin moves only at the next safe turn boundary.
    set_failback(&daemon, v1::FailbackPolicy::FailbackNextTurn).await;
    cool(&daemon, &clock, &c).await;
    assert_eq!(route_of(&pin(&daemon, &c)).0, "codex");
    clock.advance(Duration::seconds(120));
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("green");
    assert_eq!(
        route_of(&pin(&daemon, &c)).0,
        "codex",
        "no mid-turn migration"
    );
    let moved = end_turn(&daemon, &c)
        .await
        .expect("boundary")
        .expect("moved");
    assert_eq!(
        route_of(&moved),
        ("claude".into(), ids::ACCOUNT_CLAUDE_MAX.into(), 3)
    );
    assert!(
        end_turn(&daemon, &c).await.expect("boundary").is_none(),
        "moves once"
    );

    // FAILBACK_MANUAL: green changes nothing until an explicit Failback on the current generation.
    set_failback(&daemon, v1::FailbackPolicy::FailbackManual).await;
    cool(&daemon, &clock, &c).await;
    let fallback = pin(&daemon, &c);
    assert_eq!(route_of(&fallback).0, "codex");
    clock.advance(Duration::seconds(120));
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("green");
    let d = spawn(&daemon, ids::ROLE_PROBE, None).await;
    assert_eq!(
        route_of(&pin(&daemon, &d)).0,
        "codex",
        "manual keeps the selected route"
    );
    let stale = daemon
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(&c), 0),
                pin_generation: fallback.generation - 1,
            },
        )
        .await
        .expect("stale failback");
    assert_rejected(&stale, v1::IssueCode::RevisionConflict);
    let manual = daemon
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(&c), 0),
                pin_generation: fallback.generation,
            },
        )
        .await
        .expect("failback");
    assert_accepted(&manual);
    assert_eq!(
        route_of(&pin(&daemon, &c)),
        (
            "claude".into(),
            ids::ACCOUNT_CLAUDE_MAX.into(),
            fallback.generation + 1
        )
    );
    let e = spawn(&daemon, ids::ROLE_PROBE, None).await;
    assert_eq!(route_of(&pin(&daemon, &e)).0, "claude");
}

#[tokio::test]
async fn account_drain_and_disconnect_lifecycle() {
    let dir = TestDir::new("lifecycle");
    let daemon = open_seeded(&dir, clock());
    let status = |key: &str| {
        daemon.read(|s| {
            s.get::<v1::Account>(key)
                .map(|a| (a.status, a.pending_status))
                .expect("account")
        })
    };
    let set = |status: v1::AccountLifecycleStatus, drain: v1::AccountDrainPolicy, key: String| {
        v1::SetAccountStatusRequest {
            harness_id: ids::HARNESS_CODEX.into(),
            account_id: ids::ACCOUNT_NORTH.into(),
            status: Some(status as i32),
            drain_policy: Some(drain as i32),
            idempotency_key: key,
        }
    };
    use v1::AccountDrainPolicy::{
        AccountDrainForceMigratePins as Force, AccountDrainKeepPins as Keep,
    };
    use v1::AccountLifecycleStatus::*;
    let north_pins = |d: &AkortDaemon| {
        d.read(|s| {
            s.tables
                .pins
                .values()
                .filter(|p| p.account_key == ids::ACCOUNT_NORTH)
                .count()
        })
    };
    assert_eq!(north_pins(&daemon), 8);

    let drain = daemon
        .submit(&owner(), set(AccountStatusDraining, Keep, rid()))
        .await
        .expect("drain");
    assert_accepted(&drain);
    assert_eq!(north_pins(&daemon), 8, "draining preserves pins");
    let launched = spawn(&daemon, "worker", Some(ids::POOL_CODEX_ATLAS)).await;
    assert_eq!(
        pin(&daemon, &launched).account_key,
        ids::ACCOUNT_CODEX_TEAM,
        "draining admits no new pins"
    );

    let keep = daemon
        .submit(&owner(), set(AccountStatusDisconnected, Keep, rid()))
        .await
        .expect("keep");
    assert_accepted(&keep);
    assert_eq!(
        status(ids::ACCOUNT_NORTH),
        (
            Some(AccountStatusDraining as i32),
            Some(AccountStatusDisconnected as i32)
        )
    );
    let disabled = daemon
        .submit(&owner(), set(AccountStatusDisabled, Keep, rid()))
        .await
        .expect("disable");
    assert_rejected(&disabled, v1::IssueCode::GateBlocked);

    let in_flight = daemon
        .submit(&owner(), set(AccountStatusDisconnected, Force, rid()))
        .await
        .expect("force mid-turn");
    assert_rejected(&in_flight, v1::IssueCode::OwnershipUncertain);
    assert_eq!(
        in_flight.issue.as_ref().and_then(|i| i.blocker_count),
        Some(7),
        "running turns without a recorded boundary are not safe to migrate"
    );
    let north_agents: Vec<String> = daemon.read(|s| {
        s.tables
            .pins
            .values()
            .filter(|p| p.account_key == ids::ACCOUNT_NORTH)
            .map(|p| p.agent_id.clone())
            .collect()
    });
    for agent in &north_agents {
        end_turn(&daemon, agent).await.expect("turn boundary");
    }

    let force_key = rid();
    let events_before = daemon.read(|s| s.tables.route_events.len());
    let forced = daemon
        .submit(
            &owner(),
            set(AccountStatusDisconnected, Force, force_key.clone()),
        )
        .await
        .expect("force");
    assert_accepted(&forced);
    assert_eq!(
        status(ids::ACCOUNT_NORTH),
        (Some(AccountStatusDisconnected as i32), None)
    );
    assert_eq!(north_pins(&daemon), 0);
    let moved = daemon.read(|s| s.tables.route_events.len()) - events_before;
    assert_eq!(
        moved, 8,
        "exactly one rollover or stop per old pin generation"
    );
    let replay = daemon
        .submit(&owner(), set(AccountStatusDisconnected, Force, force_key))
        .await
        .expect("replay");
    assert_eq!(replay, forced);
    assert_eq!(
        daemon.read(|s| s.tables.route_events.len()) - events_before,
        8
    );
    let reconnect = daemon
        .submit(&owner(), set(AccountStatusActive, Keep, rid()))
        .await
        .expect("reactivate");
    assert_rejected(&reconnect, v1::IssueCode::GateBlocked);
    let connect = daemon
        .submit(
            &owner(),
            v1::ConnectAccountRequest {
                meta: meta(entity(ids::POOL_CODEX_ATLAS), 0),
                host_profile_ref: Some(v1::Ref {
                    kind: ids::HARNESS_CODEX.into(),
                    id: ids::ACCOUNT_NORTH.into(),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("connect");
    assert_accepted(&connect);
    assert_eq!(
        status(ids::ACCOUNT_NORTH),
        (Some(AccountStatusActive as i32), None)
    );
}

#[tokio::test]
async fn manual_failback_and_force_drain_require_reconciled_turn_boundary() {
    let dir = TestDir::new("turn-boundary");
    let clock = clock();
    let daemon = open_seeded(&dir, clock.clone());
    install_probe_policy(&daemon).await;
    set_failback(&daemon, v1::FailbackPolicy::FailbackManual).await;

    let agent = spawn(&daemon, ids::ROLE_PROBE, None).await;
    cool(&daemon, &clock, &agent).await;
    cool(&daemon, &clock, &agent).await;
    let fallback_pin = pin(&daemon, &agent);
    assert_eq!(fallback_pin.account_key, ids::ACCOUNT_NORTH);

    clock.advance(Duration::seconds(120));
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("primary green");

    report(
        &daemon,
        &agent,
        error(ErrorClass::TransientNetwork, None, None),
    )
    .await;

    let blocked_failback = daemon
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(&agent), 0),
                pin_generation: fallback_pin.generation,
            },
        )
        .await
        .expect("manual failback with uncertain turn");
    assert_rejected(&blocked_failback, v1::IssueCode::OwnershipUncertain);
    assert_eq!(pin(&daemon, &agent).generation, fallback_pin.generation);

    let blocked_force = daemon
        .submit(
            &owner(),
            v1::SetAccountStatusRequest {
                harness_id: ids::HARNESS_CODEX.into(),
                account_id: ids::ACCOUNT_NORTH.into(),
                status: Some(v1::AccountLifecycleStatus::AccountStatusDisconnected as i32),
                drain_policy: Some(v1::AccountDrainPolicy::AccountDrainForceMigratePins as i32),
                idempotency_key: rid(),
            },
        )
        .await
        .expect("force drain with uncertain turn");
    assert_rejected(&blocked_force, v1::IssueCode::OwnershipUncertain);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_NORTH);

    assert_eq!(
        end_turn(&daemon, &agent)
            .await
            .expect_err("no boundary while the overlay is open")
            .message(),
        "ISSUE_CODE_OWNERSHIP_UNCERTAIN"
    );
    daemon
        .report_green(ids::ACCOUNT_NORTH)
        .await
        .expect("reconcile overlay");

    // Reconciled but the turn never ended: an empty effect ledger alone is not a safe boundary.
    let mid_turn = daemon
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(&agent), 0),
                pin_generation: fallback_pin.generation,
            },
        )
        .await
        .expect("manual failback mid-turn");
    assert_rejected(&mid_turn, v1::IssueCode::OwnershipUncertain);
    assert_eq!(pin(&daemon, &agent).generation, fallback_pin.generation);

    end_turn(&daemon, &agent).await.expect("turn boundary");
    let manual = daemon
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(&agent), 0),
                pin_generation: fallback_pin.generation,
            },
        )
        .await
        .expect("manual failback after reconcile");
    assert_accepted(&manual);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_MAX);
}

#[tokio::test]
async fn keep_pins_disconnect_waits_for_both_pins_and_in_flight_reservations() {
    let dir = TestDir::new("keep-pins-res");
    let daemon = open_seeded(&dir, clock());
    let status = |key: &str| {
        daemon.read(|s| {
            s.get::<v1::Account>(key)
                .map(|a| (a.status, a.pending_status))
                .expect("account")
        })
    };
    let pins_on_max = daemon.read(|s| {
        s.tables
            .pins
            .values()
            .filter(|p| p.account_key == ids::ACCOUNT_CLAUDE_MAX)
            .count()
    });
    assert_eq!(pins_on_max, 0);

    assert_eq!(
        daemon
            .reserve_account_slot(ids::ACCOUNT_CLAUDE_MAX)
            .await
            .expect("reserve"),
        1
    );
    let keep = daemon
        .submit(
            &owner(),
            v1::SetAccountStatusRequest {
                harness_id: ids::HARNESS_CLAUDE.into(),
                account_id: ids::ACCOUNT_CLAUDE_MAX.into(),
                status: Some(v1::AccountLifecycleStatus::AccountStatusDisconnected as i32),
                drain_policy: Some(v1::AccountDrainPolicy::AccountDrainKeepPins as i32),
                idempotency_key: rid(),
            },
        )
        .await
        .expect("keep pins disconnect");
    assert_accepted(&keep);
    assert_eq!(
        status(ids::ACCOUNT_CLAUDE_MAX),
        (
            Some(v1::AccountLifecycleStatus::AccountStatusDraining as i32),
            Some(v1::AccountLifecycleStatus::AccountStatusDisconnected as i32),
        ),
        "must remain draining while in-flight reservation > 0"
    );

    assert_eq!(
        daemon
            .release_account_reservation(ids::ACCOUNT_CLAUDE_MAX)
            .await
            .expect("release reservation"),
        0
    );
    assert_eq!(
        status(ids::ACCOUNT_CLAUDE_MAX),
        (
            Some(v1::AccountLifecycleStatus::AccountStatusDisconnected as i32),
            None,
        ),
        "disconnects once both pins and in-flight reservations reach 0"
    );
}

#[tokio::test]
async fn delayed_turn_boundary_from_an_earlier_turn_or_pin_cannot_settle_the_current_turn() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use akort_daemon::Io;
    use akort_daemon::remote::{ToolCall, ToolExecutor, ToolOutcome};
    use akort_daemon::server::AkortService;
    use akort_daemon::v1::tree_service_server::TreeService;

    #[derive(Default)]
    struct CountingExecutor(AtomicUsize);

    impl ToolExecutor for CountingExecutor {
        fn execute(&self, call: ToolCall) -> Io<'_, Result<String, String>> {
            let count = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move { Ok(format!("{}:{count}", call.call_id)) })
        }
    }

    let dir = TestDir::new("stale-boundary");
    let clock = clock();
    let daemon = open_seeded(&dir, clock.clone());
    install_probe_policy(&daemon).await;
    set_failback(&daemon, v1::FailbackPolicy::FailbackManual).await;

    let agent = spawn(&daemon, ids::ROLE_PROBE, None).await;
    let (first_turn, first_pin_generation) = daemon.active_turn(&agent).expect("turn 1");
    let first_turn_generation = daemon
        .active_turn_generation(&agent)
        .expect("turn generation 1");
    let executor = CountingExecutor::default();
    let owner_epoch = daemon
        .read(|s| {
            akort_daemon::remote::mission_owner_epoch(s, ids::MISSION_LIVE).map(|(epoch, _)| epoch)
        })
        .expect("owner epoch");
    let first_call = daemon
        .apply_tool_proposal(
            ToolCall {
                agent_id: agent.clone(),
                turn_id: first_turn.clone(),
                call_id: "call-pre-recovery".into(),
                tool_key: "edit_file".into(),
                arguments: "{}".into(),
                owner_epoch,
            },
            &executor,
        )
        .await
        .expect("initial tool call");
    assert_eq!(
        first_call,
        ToolOutcome::Executed("ok:call-pre-recovery:1".into())
    );
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);

    cool(&daemon, &clock, &agent).await;
    cool(&daemon, &clock, &agent).await;
    let fallback_pin = pin(&daemon, &agent);
    assert_ne!(fallback_pin.generation, first_pin_generation);
    clock.advance(Duration::seconds(120));
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("primary green");

    let settled = || daemon.read(|s| s.internal.agents.get(&agent).map(|m| m.turn_settled));
    let failback = || {
        let request = v1::FailbackRequest {
            meta: meta(entity(&agent), 0),
            pin_generation: fallback_pin.generation,
        };
        let daemon = daemon.clone();
        async move { daemon.submit(&owner(), request).await.expect("failback") }
    };
    let force_drain = || {
        let request = v1::SetAccountStatusRequest {
            harness_id: ids::HARNESS_CODEX.into(),
            account_id: ids::ACCOUNT_NORTH.into(),
            status: Some(v1::AccountLifecycleStatus::AccountStatusDisconnected as i32),
            drain_policy: Some(v1::AccountDrainPolicy::AccountDrainForceMigratePins as i32),
            idempotency_key: rid(),
        };
        let daemon = daemon.clone();
        async move { daemon.submit(&owner(), request).await.expect("force") }
    };

    // A boundary observed on the pre-rollover pin is stale even for the same turn and generation.
    let stale_pin = daemon
        .turn_boundary(
            &agent,
            &first_turn,
            first_turn_generation,
            first_pin_generation,
        )
        .await
        .expect_err("stale pin generation");
    assert_eq!(stale_pin.message(), "ISSUE_CODE_STALE_TURN");
    assert_eq!(settled(), Some(false));

    // Recovery continuation keeps logical turn_id for effect-ledger reuse while bumping turn_generation.
    daemon
        .recovery_pause("rec-stale-boundary", vec![agent.clone()])
        .await
        .expect("recovery pause");
    AkortService::new(daemon.clone())
        .resume_all(owner_request(
            &daemon,
            v1::ResumeAllRequest {
                recovery_id: "rec-stale-boundary".into(),
                lead_ids: vec![agent.clone()],
                idempotency_key: rid(),
            },
        ))
        .await
        .expect("resume all");
    let (resumed_turn, pin_generation) = daemon.active_turn(&agent).expect("resumed turn");
    let resumed_turn_generation = daemon
        .active_turn_generation(&agent)
        .expect("resumed turn generation");
    assert_eq!(
        resumed_turn, first_turn,
        "recovery continuation preserves logical turn_id"
    );
    assert_eq!(
        resumed_turn_generation,
        first_turn_generation + 1,
        "recovery continuation advances turn_generation"
    );
    assert_eq!(pin_generation, fallback_pin.generation);

    // Replaying the committed tool call under the resumed logical turn reuses the ledger result.
    let replayed_call = daemon
        .apply_tool_proposal(
            ToolCall {
                agent_id: agent.clone(),
                turn_id: resumed_turn.clone(),
                call_id: "call-pre-recovery".into(),
                tool_key: "edit_file".into(),
                arguments: "{}".into(),
                owner_epoch,
            },
            &executor,
        )
        .await
        .expect("replayed tool call after recovery");
    assert_eq!(
        replayed_call,
        ToolOutcome::Reused("ok:call-pre-recovery:1".into())
    );
    assert_eq!(
        executor.0.load(Ordering::SeqCst),
        1,
        "zero duplicate tool execution across recovery"
    );

    // A delayed boundary from the prior turn_generation cannot settle the resumed turn.
    let delayed = daemon
        .turn_boundary(
            &agent,
            &resumed_turn,
            first_turn_generation,
            fallback_pin.generation,
        )
        .await
        .expect_err("delayed boundary of prior turn_generation");
    assert_eq!(delayed.message(), "ISSUE_CODE_STALE_TURN");
    assert_eq!(settled(), Some(false));
    assert_rejected(&failback().await, v1::IssueCode::OwnershipUncertain);
    assert_rejected(&force_drain().await, v1::IssueCode::OwnershipUncertain);
    assert_eq!(pin(&daemon, &agent), fallback_pin);

    // The boundary of the resumed turn_generation on the current pin settles it and authorizes failback.
    daemon
        .turn_boundary(
            &agent,
            &resumed_turn,
            resumed_turn_generation,
            fallback_pin.generation,
        )
        .await
        .expect("current boundary");
    assert_eq!(settled(), Some(true));
    assert_accepted(&failback().await);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_MAX);
}

#[tokio::test]
async fn set_agent_route_generation_conflict_next_turn_and_immediate() {
    let dir = TestDir::new("set-agent-route");
    let clock = clock();
    let daemon = open_seeded(&dir, clock);
    install_probe_policy(&daemon).await;
    let agent = spawn(&daemon, ids::ROLE_PROBE, None).await;
    let initial = pin(&daemon, &agent);
    assert_eq!(initial.generation, 1);

    let codex = v1::RouteTarget {
        environment_id: ids::ENV_LOCAL.into(),
        harness_key: ids::HARNESS_CODEX.into(),
        model_key: ids::MODEL_GPT5.into(),
        pool_key: ids::POOL_CODEX_ATLAS.into(),
        effort_key: None,
        execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
    };
    let stale = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(codex.clone()),
                context_policy: Some(v1::ContextPolicy::Compact as i32),
                apply_timing: Some(v1::RouteApplyTiming::NextTurn as i32),
                expected_generation: 99,
                target_account_key: None,
            },
        )
        .await
        .expect("stale generation");
    assert_rejected(&stale, v1::IssueCode::RevisionConflict);
    let conflict_issue = stale.issue.as_ref().expect("issue");
    assert_eq!(conflict_issue.current_revision, Some(1));
    assert_eq!(conflict_issue.winner, initial.r#ref);

    let wrong_pool = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(codex.clone()),
                context_policy: Some(v1::ContextPolicy::Keep as i32),
                apply_timing: Some(v1::RouteApplyTiming::NextTurn as i32),
                expected_generation: 1,
                target_account_key: Some(ids::ACCOUNT_CLAUDE_MAX.into()),
            },
        )
        .await
        .expect("wrong pool account");
    assert_rejected(&wrong_pool, v1::IssueCode::InvalidArgument);

    report(
        &daemon,
        &agent,
        error(ErrorClass::TransientNetwork, None, None),
    )
    .await;
    let blocked_immediate = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(codex.clone()),
                context_policy: Some(v1::ContextPolicy::Keep as i32),
                apply_timing: Some(v1::RouteApplyTiming::Immediate as i32),
                expected_generation: 1,
                target_account_key: Some(ids::ACCOUNT_CODEX_TEAM.into()),
            },
        )
        .await
        .expect("immediate while overlay open");
    assert_rejected(&blocked_immediate, v1::IssueCode::OwnershipUncertain);
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("reconcile overlay");

    let queued = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(codex.clone()),
                context_policy: Some(v1::ContextPolicy::Compact as i32),
                apply_timing: Some(v1::RouteApplyTiming::NextTurn as i32),
                expected_generation: 1,
                target_account_key: Some(ids::ACCOUNT_CODEX_TEAM.into()),
            },
        )
        .await
        .expect("next-turn queue");
    assert_eq!(phase(&queued), v1::ReceiptPhase::Accepted);
    assert_eq!(queued.revision, 1);
    assert_eq!(pin(&daemon, &agent).generation, 1);

    let agent_copy = agent.clone();
    daemon
        .host(move |tx| {
            tx.internal()
                .agents
                .get_mut(&agent_copy)
                .expect("agent meta")
                .failback_pending = true;
            Ok(())
        })
        .await
        .expect("host")
        .expect("set failback_pending");

    let switched = end_turn(&daemon, &agent)
        .await
        .expect("turn boundary")
        .expect("applied pending route");
    assert_eq!(switched.generation, 2);
    assert_eq!(switched.account_key, ids::ACCOUNT_CODEX_TEAM);
    assert_eq!(
        switched.route.as_ref().map(|r| r.harness_key.as_str()),
        Some(ids::HARNESS_CODEX)
    );
    let resolved_apply = match daemon
        .get_receipt(
            &owner(),
            v1::ReceiptQuery {
                environment_id: ids::ENV_LOCAL.into(),
                device_id: "desktop-local".into(),
                client_request_id: queued.client_request_id.clone(),
            },
        )
        .await
        .expect("get_receipt after apply")
        .lookup
    {
        Some(v1::receipt_lookup::Lookup::Receipt(receipt)) => receipt,
        other => panic!("expected terminal receipt on apply, got {other:?}"),
    };
    assert_eq!(phase(&resolved_apply), v1::ReceiptPhase::Completed);
    assert_eq!(resolved_apply.revision, 2);
    assert_eq!(resolved_apply.result, switched.r#ref);
    let flags = daemon.read(|s| {
        let meta = s.internal.agents.get(&agent).expect("agent meta");
        (meta.pending_route.is_some(), meta.failback_pending)
    });
    assert_eq!(flags, (false, false));

    let immediate = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(codex.clone()),
                context_policy: Some(v1::ContextPolicy::Keep as i32),
                apply_timing: Some(v1::RouteApplyTiming::Immediate as i32),
                expected_generation: 2,
                target_account_key: Some(ids::ACCOUNT_CODEX_TEAM.into()),
            },
        )
        .await
        .expect("immediate settled");
    assert_eq!(phase(&immediate), v1::ReceiptPhase::Completed);
    assert_eq!(pin(&daemon, &agent).generation, 3);

    let next_when_settled = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(codex),
                context_policy: Some(v1::ContextPolicy::Fresh as i32),
                apply_timing: Some(v1::RouteApplyTiming::NextTurn as i32),
                expected_generation: 3,
                target_account_key: Some(ids::ACCOUNT_NORTH.into()),
            },
        )
        .await
        .expect("next-turn when settled");
    assert_eq!(phase(&next_when_settled), v1::ReceiptPhase::Completed);
    assert_eq!(pin(&daemon, &agent).generation, 4);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_NORTH);

    let thread_id = daemon.read(|s| s.get::<v1::Agent>(&agent).expect("agent").thread_id.clone());
    let handoffs: Vec<v1::HandoffNotice> = daemon.read(|s| {
        let mut items: Vec<_> = s
            .tables
            .transcript
            .values()
            .filter(|t| t.thread_id == thread_id)
            .collect();
        items.sort_by_key(|t| t.ordinal);
        items
            .into_iter()
            .filter_map(|t| match &t.body {
                Some(v1::transcript_item::Body::Handoff(h)) => Some(h.clone()),
                _ => None,
            })
            .collect()
    });
    assert_eq!(handoffs.len(), 3);
    assert_eq!(handoffs[0].reason, Some(v1::HandoffReason::Manual as i32));
    assert_eq!(handoffs[0].cache_impact, Some(v1::CacheImpact::Cold as i32));
    assert_eq!(handoffs[1].cache_impact, Some(v1::CacheImpact::Warm as i32));
    assert_eq!(handoffs[2].cache_impact, Some(v1::CacheImpact::Cold as i32));
    assert!(
        handoffs.iter().all(|h| h.summary_stats.is_none()),
        "unobserved handoffs omit summary_stats instead of fabricating zeros"
    );
}

#[tokio::test]
async fn outage_failover_enforces_45s_minimum_and_emits_all_four_handoff_reasons() {
    let dir = TestDir::new("outage-45s-handoffs");
    let clock = clock();
    let daemon = open_seeded(&dir, clock.clone());
    install_probe_policy(&daemon).await;

    let mut invalid_policy = daemon
        .read(|s| s.get::<v1::FallbackPolicy>(POLICY_PROBE).cloned())
        .expect("probe policy");
    let policy_rev = invalid_policy
        .r#ref
        .as_ref()
        .map(|r| r.revision)
        .unwrap_or(0);
    invalid_policy
        .trigger
        .as_mut()
        .expect("trigger")
        .on_provider_outage_after_secs = Some(44);
    let rejected = daemon
        .submit(
            &owner(),
            v1::SetFallbackPolicyRequest {
                meta: meta(local(), policy_rev),
                policy: Some(invalid_policy.clone()),
                entries_ref: None,
            },
        )
        .await
        .expect("reject <45s outage");
    assert_rejected(&rejected, v1::IssueCode::InvalidArgument);

    invalid_policy
        .trigger
        .as_mut()
        .expect("trigger")
        .on_provider_outage_after_secs = Some(45);
    let accepted_45 = daemon
        .submit(
            &owner(),
            v1::SetFallbackPolicyRequest {
                meta: meta(local(), policy_rev),
                policy: Some(invalid_policy),
                entries_ref: None,
            },
        )
        .await
        .expect("accept 45s outage");
    assert_accepted(&accepted_45);

    daemon
        .host(|tx| {
            let mut policy = tx
                .get::<v1::FallbackPolicy>(POLICY_PROBE)
                .cloned()
                .expect("policy");
            policy
                .trigger
                .as_mut()
                .expect("trigger")
                .on_provider_outage_after_secs = Some(10);
            tx.put(policy);
            Ok(())
        })
        .await
        .expect("host")
        .expect("inject legacy <45s policy");

    let agent = spawn(&daemon, ids::ROLE_PROBE, None).await;
    let thread_id = daemon.read(|s| s.get::<v1::Agent>(&agent).expect("agent").thread_id.clone());
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_MAX);

    let first_outage = report(
        &daemon,
        &agent,
        error(ErrorClass::ProviderOutage, None, None),
    )
    .await;
    assert!(matches!(
        first_outage,
        ErrorOutcome::Applied {
            reaction: Reaction::Reconnecting,
            pin: None,
        }
    ));
    clock.advance(Duration::seconds(30));
    let still_waiting = report(
        &daemon,
        &agent,
        error(ErrorClass::ProviderOutage, None, None),
    )
    .await;
    assert!(
        matches!(still_waiting, ErrorOutcome::Applied { pin: None, .. }),
        "45s floor blocks outage rollover at 30s even if stored threshold is 10s"
    );
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_MAX);
    clock.advance(Duration::seconds(15));
    let rolled_outage = report(
        &daemon,
        &agent,
        error(ErrorClass::ProviderOutage, None, None),
    )
    .await;
    assert!(
        matches!(rolled_outage, ErrorOutcome::Applied { pin: Some(_), .. }),
        "outage rolls over once the 45s floor is reached"
    );
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_TEAM);

    let resets = clock.now_plus(120);
    let rolled_quota_1 = report(
        &daemon,
        &agent,
        error(ErrorClass::MacroQuotaExhausted, None, Some(resets)),
    )
    .await;
    assert_eq!(reaction(&rolled_quota_1), Reaction::CooldownAndRollover);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_MAX);
    let rolled_quota_2 = report(
        &daemon,
        &agent,
        error(ErrorClass::MacroQuotaExhausted, None, Some(resets)),
    )
    .await;
    assert_eq!(reaction(&rolled_quota_2), Reaction::CooldownAndRollover);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_NORTH);

    clock.advance(Duration::seconds(180));
    daemon
        .report_green(ids::ACCOUNT_CLAUDE_MAX)
        .await
        .expect("primary green");
    end_turn(&daemon, &agent)
        .await
        .expect("settle before failback");
    let fb = daemon
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(&agent), 0),
                pin_generation: pin(&daemon, &agent).generation,
            },
        )
        .await
        .expect("failback");
    assert_accepted(&fb);
    assert_eq!(pin(&daemon, &agent).account_key, ids::ACCOUNT_CLAUDE_MAX);

    let manual = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(v1::RouteTarget {
                    environment_id: ids::ENV_LOCAL.into(),
                    harness_key: ids::HARNESS_CODEX.into(),
                    model_key: ids::MODEL_GPT5.into(),
                    pool_key: ids::POOL_CODEX_ATLAS.into(),
                    effort_key: None,
                    execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
                }),
                context_policy: Some(v1::ContextPolicy::Keep as i32),
                apply_timing: Some(v1::RouteApplyTiming::Immediate as i32),
                expected_generation: pin(&daemon, &agent).generation,
                target_account_key: Some(ids::ACCOUNT_NORTH.into()),
            },
        )
        .await
        .expect("manual route");
    assert_accepted(&manual);

    let reasons: Vec<i32> = daemon.read(|s| {
        let mut items: Vec<_> = s
            .tables
            .transcript
            .values()
            .filter(|t| t.thread_id == thread_id)
            .collect();
        items.sort_by_key(|t| t.ordinal);
        items
            .into_iter()
            .filter_map(|t| match &t.body {
                Some(v1::transcript_item::Body::Handoff(h)) => h.reason,
                _ => None,
            })
            .collect()
    });
    assert_eq!(
        reasons,
        vec![
            v1::HandoffReason::Outage as i32,
            v1::HandoffReason::Quota as i32,
            v1::HandoffReason::Quota as i32,
            v1::HandoffReason::Failback as i32,
            v1::HandoffReason::Manual as i32,
        ]
    );

    // Seeded Atlas agent-map-view supports live Failback directly once primary pool recovers.
    let seeded_dir = TestDir::new("atlas-live-failback");
    let seeded_clock = common::clock();
    let seeded = open_seeded(&seeded_dir, seeded_clock.clone());
    seeded_clock.advance(Duration::hours(4));
    seeded
        .report_green(ids::ACCOUNT_CODEX_STUDIO)
        .await
        .expect("studio green");
    let map_pin = pin(&seeded, ids::AGENT_MAP_VIEW);
    let live_fb = seeded
        .submit(
            &owner(),
            v1::FailbackRequest {
                meta: meta(entity(ids::AGENT_MAP_VIEW), 0),
                pin_generation: map_pin.generation,
            },
        )
        .await
        .expect("seeded map-view failback");
    assert_accepted(&live_fb);
    assert_eq!(
        pin(&seeded, ids::AGENT_MAP_VIEW).generation,
        map_pin.generation + 1
    );
}

#[tokio::test]
async fn turn_boundary_settles_independently_and_draining_force_migrate_and_bounds() {
    let dir = TestDir::new("turn-boundary-fence-drain-bounds");
    let clock = common::clock();
    let daemon = open_seeded(&dir, clock);
    install_probe_policy(&daemon).await;
    let agent = spawn(&daemon, ids::ROLE_PROBE, None).await;
    assert_eq!(pin(&daemon, &agent).generation, 1);

    let claude = v1::RouteTarget {
        environment_id: ids::ENV_LOCAL.into(),
        harness_key: ids::HARNESS_CLAUDE.into(),
        model_key: ids::MODEL_CLAUDE_OPUS.into(),
        pool_key: ids::POOL_CLAUDE.into(),
        effort_key: None,
        execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
    };
    let queued = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(claude),
                context_policy: Some(v1::ContextPolicy::Compact as i32),
                apply_timing: Some(v1::RouteApplyTiming::NextTurn as i32),
                expected_generation: 1,
                target_account_key: Some(ids::ACCOUNT_CLAUDE_TEAM.into()),
            },
        )
        .await
        .expect("queue next turn");
    assert_eq!(phase(&queued), v1::ReceiptPhase::Accepted);

    let drain_claude = daemon
        .submit(
            &owner(),
            v1::SetAccountStatusRequest {
                idempotency_key: rid(),
                harness_id: ids::HARNESS_CLAUDE.into(),
                account_id: ids::ACCOUNT_CLAUDE_TEAM.into(),
                status: Some(v1::AccountLifecycleStatus::AccountStatusDraining as i32),
                drain_policy: Some(v1::AccountDrainPolicy::AccountDrainForceMigratePins as i32),
            },
        )
        .await
        .expect("draining force migrate");
    assert_eq!(phase(&drain_claude), v1::ReceiptPhase::Completed);
    assert_eq!(
        daemon.read(|s| s
            .get::<v1::Account>(ids::ACCOUNT_CLAUDE_TEAM)
            .unwrap()
            .status),
        Some(v1::AccountLifecycleStatus::AccountStatusDraining as i32)
    );
    assert_eq!(
        pin(&daemon, ids::AGENT_COORDINATOR).account_key,
        ids::ACCOUNT_CLAUDE_MAX
    );

    let switched = end_turn(&daemon, &agent)
        .await
        .expect("turn boundary must not fail when pending target became draining");
    assert!(switched.is_none());
    let (settled, pending_cleared) = daemon.read(|s| {
        let meta = &s.internal.agents[&agent];
        (meta.turn_settled, meta.pending_route.is_none())
    });
    assert!(settled, "turn_settled must commit independently");
    assert!(
        pending_cleared,
        "unresolvable pending_route must be discarded"
    );
    let resolved_discard = match daemon
        .get_receipt(
            &owner(),
            v1::ReceiptQuery {
                environment_id: ids::ENV_LOCAL.into(),
                device_id: "desktop-local".into(),
                client_request_id: queued.client_request_id.clone(),
            },
        )
        .await
        .expect("get_receipt after lost-target discard")
        .lookup
    {
        Some(v1::receipt_lookup::Lookup::Receipt(receipt)) => receipt,
        other => panic!("expected rejected receipt on lost-target discard, got {other:?}"),
    };
    assert_rejected(&resolved_discard, v1::IssueCode::GateBlocked);

    // Stale generation discard (rollover before turn_boundary) settles original command_id with RevisionConflict.
    let agent_stale = spawn(&daemon, ids::ROLE_PROBE, None).await;
    let stale_queued = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent_stale), 0),
                agent_id: agent_stale.clone(),
                target_route: Some(v1::RouteTarget {
                    environment_id: ids::ENV_LOCAL.into(),
                    harness_key: ids::HARNESS_CODEX.into(),
                    model_key: ids::MODEL_GPT5.into(),
                    pool_key: ids::POOL_CODEX_ATLAS.into(),
                    effort_key: None,
                    execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
                }),
                context_policy: Some(v1::ContextPolicy::Compact as i32),
                apply_timing: Some(v1::RouteApplyTiming::NextTurn as i32),
                expected_generation: 1,
                target_account_key: Some(ids::ACCOUNT_CODEX_TEAM.into()),
            },
        )
        .await
        .expect("queue stale next turn");
    assert_eq!(phase(&stale_queued), v1::ReceiptPhase::Accepted);
    let resets = common::clock().now_plus(120);
    let rolled = report(
        &daemon,
        &agent_stale,
        error(ErrorClass::MacroQuotaExhausted, None, Some(resets)),
    )
    .await;
    assert_eq!(reaction(&rolled), Reaction::CooldownAndRollover);
    assert!(
        end_turn(&daemon, &agent_stale)
            .await
            .expect("end turn")
            .is_none()
    );
    let resolved_stale = match daemon
        .get_receipt(
            &owner(),
            v1::ReceiptQuery {
                environment_id: ids::ENV_LOCAL.into(),
                device_id: "desktop-local".into(),
                client_request_id: stale_queued.client_request_id.clone(),
            },
        )
        .await
        .expect("get_receipt after stale discard")
        .lookup
    {
        Some(v1::receipt_lookup::Lookup::Receipt(receipt)) => receipt,
        other => panic!("expected rejected receipt on stale discard, got {other:?}"),
    };
    assert_rejected(&resolved_stale, v1::IssueCode::RevisionConflict);

    let mut invalid_policy = daemon
        .read(|s| s.get::<v1::FallbackPolicy>(POLICY_PROBE).cloned())
        .expect("probe policy");
    let policy_rev = invalid_policy.r#ref.as_ref().map_or(0, |r| r.revision);
    invalid_policy
        .trigger
        .as_mut()
        .expect("trigger")
        .on_provider_outage_after_secs = Some(akort_proto::MAX_OUTAGE_FAILOVER_SECS + 1);
    let too_long = daemon
        .submit(
            &owner(),
            v1::SetFallbackPolicyRequest {
                meta: meta(entity(POLICY_PROBE), policy_rev),
                policy: Some(invalid_policy),
                entries_ref: None,
            },
        )
        .await
        .expect("outage above max");
    assert_rejected(&too_long, v1::IssueCode::InvalidArgument);

    // Explicit target_account_key enforces account_admits health and slot capacity.
    daemon
        .host(|tx| {
            let mut acct = tx
                .get::<v1::Account>(ids::ACCOUNT_NORTH)
                .cloned()
                .expect("north account");
            acct.health = Some(v1::AccountHealth::Degraded as i32);
            if let Some(r) = acct.r#ref.as_mut() {
                r.revision += 1;
            }
            tx.put(acct);
            Ok(())
        })
        .await
        .expect("host")
        .expect("degrade north");
    let degraded_route = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(v1::RouteTarget {
                    environment_id: ids::ENV_LOCAL.into(),
                    harness_key: ids::HARNESS_CODEX.into(),
                    model_key: ids::MODEL_GPT5.into(),
                    pool_key: ids::POOL_CODEX_ATLAS.into(),
                    effort_key: None,
                    execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
                }),
                context_policy: Some(v1::ContextPolicy::Keep as i32),
                apply_timing: Some(v1::RouteApplyTiming::Immediate as i32),
                expected_generation: pin(&daemon, &agent).generation,
                target_account_key: Some(ids::ACCOUNT_NORTH.into()),
            },
        )
        .await
        .expect("degraded explicit route");
    assert_rejected(&degraded_route, v1::IssueCode::GateBlocked);
}

#[tokio::test]
async fn connect_account_keeps_unverified_health_until_probed_and_admits_consistently() {
    let dir = TestDir::new("connect-account-unverified-health");
    let clock = clock();
    let daemon = open_seeded(&dir, clock);
    let now_ms = daemon.now().timestamp_millis();

    let created = daemon
        .submit(
            &owner(),
            v1::ConnectAccountRequest {
                meta: meta(entity(ids::POOL_CODEX_ATLAS), 0),
                host_profile_ref: Some(v1::Ref {
                    kind: ids::HARNESS_CODEX.into(),
                    id: "codex-unprobed".into(),
                    revision: 0,
                    environment_id: ids::ENV_LOCAL.into(),
                }),
            },
        )
        .await
        .expect("connect new account");
    assert_eq!(phase(&created), v1::ReceiptPhase::Completed);
    let unprobed = daemon
        .read(|s| s.get::<v1::Account>("codex-unprobed").cloned())
        .expect("new account stored");
    assert_eq!(
        unprobed.status,
        Some(v1::AccountLifecycleStatus::AccountStatusActive as i32)
    );
    assert_eq!(unprobed.health, Some(v1::AccountHealth::Unknown as i32));
    assert!(
        unprobed.measured_at.is_none(),
        "connect_account must not fabricate a probe timestamp"
    );

    assert!(daemon.read(|s| akort_daemon::scheduler::account_admits(s, "codex-unprobed", now_ms)));
    let ranked =
        daemon.read(|s| akort_daemon::scheduler::ranked_accounts(s, ids::POOL_CODEX_ATLAS, now_ms));
    assert!(ranked.iter().any(|k| k == "codex-unprobed"));
    assert_eq!(
        ranked.last().map(String::as_str),
        Some("codex-unprobed"),
        "verified healthy accounts rank ahead of unprobed accounts in the same pool"
    );

    let drained = daemon
        .submit(
            &owner(),
            v1::SetAccountStatusRequest {
                idempotency_key: rid(),
                harness_id: ids::HARNESS_CODEX.into(),
                account_id: "codex-unprobed".into(),
                status: Some(v1::AccountLifecycleStatus::AccountStatusDraining as i32),
                drain_policy: Some(v1::AccountDrainPolicy::AccountDrainKeepPins as i32),
            },
        )
        .await
        .expect("drain unprobed account");
    assert_eq!(phase(&drained), v1::ReceiptPhase::Completed);
    assert!(!daemon.read(|s| akort_daemon::scheduler::account_admits(s, "codex-unprobed", now_ms)));
    let reactivated = daemon
        .submit(
            &owner(),
            v1::SetAccountStatusRequest {
                idempotency_key: rid(),
                harness_id: ids::HARNESS_CODEX.into(),
                account_id: "codex-unprobed".into(),
                status: Some(v1::AccountLifecycleStatus::AccountStatusActive as i32),
                drain_policy: Some(v1::AccountDrainPolicy::AccountDrainKeepPins as i32),
            },
        )
        .await
        .expect("reactivate unprobed account");
    assert_eq!(phase(&reactivated), v1::ReceiptPhase::Completed);

    // Explicit routing to an unprobed ACTIVE account succeeds.
    let agent = spawn(&daemon, ids::ROLE_PROBE, Some(ids::POOL_CODEX_ATLAS)).await;
    let routed = daemon
        .submit(
            &owner(),
            v1::SetAgentRouteRequest {
                meta: meta(entity(&agent), 0),
                agent_id: agent.clone(),
                target_route: Some(v1::RouteTarget {
                    environment_id: ids::ENV_LOCAL.into(),
                    harness_key: ids::HARNESS_CODEX.into(),
                    model_key: ids::MODEL_GPT5.into(),
                    pool_key: ids::POOL_CODEX_ATLAS.into(),
                    effort_key: None,
                    execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
                }),
                context_policy: Some(v1::ContextPolicy::Keep as i32),
                apply_timing: Some(v1::RouteApplyTiming::Immediate as i32),
                expected_generation: pin(&daemon, &agent).generation,
                target_account_key: Some("codex-unprobed".into()),
            },
        )
        .await
        .expect("route to unprobed account");
    assert_eq!(phase(&routed), v1::ReceiptPhase::Completed);
    assert_eq!(pin(&daemon, &agent).account_key, "codex-unprobed");

    // Reconnecting a disconnected account clears stale probed health until probed again.
    let disc = daemon
        .submit(
            &owner(),
            v1::SetAccountStatusRequest {
                idempotency_key: rid(),
                harness_id: ids::HARNESS_CLAUDE.into(),
                account_id: ids::ACCOUNT_CLAUDE_MAX.into(),
                status: Some(v1::AccountLifecycleStatus::AccountStatusDisconnected as i32),
                drain_policy: Some(v1::AccountDrainPolicy::AccountDrainKeepPins as i32),
            },
        )
        .await
        .expect("disconnect claude-max");
    assert_eq!(phase(&disc), v1::ReceiptPhase::Completed);
    let reconnected = daemon
        .submit(
            &owner(),
            v1::ConnectAccountRequest {
                meta: meta(entity(ids::POOL_CLAUDE), 0),
                host_profile_ref: Some(v1::Ref {
                    kind: ids::HARNESS_CLAUDE.into(),
                    id: ids::ACCOUNT_CLAUDE_MAX.into(),
                    revision: 0,
                    environment_id: ids::ENV_LOCAL.into(),
                }),
            },
        )
        .await
        .expect("reconnect claude-max");
    assert_eq!(phase(&reconnected), v1::ReceiptPhase::Completed);
    let claude_max = daemon
        .read(|s| s.get::<v1::Account>(ids::ACCOUNT_CLAUDE_MAX).cloned())
        .expect("claude-max");
    assert_eq!(claude_max.health, Some(v1::AccountHealth::Unknown as i32));
    assert!(claude_max.measured_at.is_none());

    // A real provider probe (report_green) promotes Unknown -> Healthy and stamps measured_at.
    daemon
        .report_green("codex-unprobed")
        .await
        .expect("probe green");
    let probed = daemon
        .read(|s| s.get::<v1::Account>("codex-unprobed").cloned())
        .expect("probed account");
    assert_eq!(probed.health, Some(v1::AccountHealth::Healthy as i32));
    assert!(probed.measured_at.is_some());

    shutdown(daemon);
}
