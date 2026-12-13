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
        Some(8),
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
        .resume_all(tonic::Request::new(v1::ResumeAllRequest {
            recovery_id: "rec-stale-boundary".into(),
            lead_ids: vec![agent.clone()],
            idempotency_key: rid(),
        }))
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
