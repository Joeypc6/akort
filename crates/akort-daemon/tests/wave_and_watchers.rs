mod common;

use std::sync::Arc;

use akort_daemon::fixture::ids;
use akort_daemon::mission::watchers::{recover_stranded, run_due, run_intent_key};
use akort_daemon::{Actor, AkortDaemon, PeerTransport, v1};
use chrono::{DateTime, Duration, Utc};
use common::*;

fn v7() -> String {
    uuid::Uuid::now_v7().to_string()
}

fn seeded(name: &str) -> (TestDir, Arc<AkortDaemon>) {
    let dir = TestDir::new(name);
    let daemon = open_seeded(&dir, clock());
    (dir, daemon)
}

/// An account-less pool, so spawned members stay Queued without a live runtime.
async fn seeded_with_pool(name: &str) -> (TestDir, Arc<AkortDaemon>) {
    let (dir, daemon) = seeded(name);
    daemon
        .host(|tx| {
            tx.put(v1::Pool {
                r#ref: Some(tx.make_ref("pools", "empty-pool", 1)),
                pool_key: "empty-pool".into(),
                harness_key: ids::HARNESS_CODEX.into(),
                label: "Empty".into(),
                account_count: 0,
            });
            Ok(())
        })
        .await
        .expect("host")
        .expect("pool");
    (dir, daemon)
}

async fn spawn(daemon: &AkortDaemon, parent: &str, wave: Option<(&str, u64)>) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::SpawnRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                parent_id: parent.into(),
                role_key: "researcher".into(),
                stages_ref: Some(v1::Ref {
                    kind: "stages".into(),
                    id: "guided".into(),
                    ..Default::default()
                }),
                route_ref: Some(v1::Ref {
                    kind: "pools".into(),
                    id: "empty-pool".into(),
                    ..Default::default()
                }),
                wave_id: wave.map(|(id, _)| id.to_owned()),
                expected_wave_generation: wave.map(|(_, generation)| generation),
                ..Default::default()
            },
        )
        .await
        .expect("spawn")
}

async fn spawn_ok(daemon: &AkortDaemon, parent: &str, wave: Option<(&str, u64)>) -> String {
    let receipt = spawn(daemon, parent, wave).await;
    assert_accepted(&receipt);
    receipt.result.expect("agent ref").id
}

async fn open_wave(
    daemon: &AkortDaemon,
    wave_id: &str,
    parent: &str,
    expected_count: Option<u64>,
) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::OpenWaveRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                wave_id: wave_id.into(),
                parent_id: parent.into(),
                rule: Some(v1::WaveRule::All as i32),
                expected_count,
                failure_policy: Some(v1::WaveFailurePolicy::WaitAllTerminal as i32),
            },
        )
        .await
        .expect("open wave")
}

async fn seal(daemon: &AkortDaemon, wave_id: &str, generation: u64) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::SealWaveRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                wave_id: wave_id.into(),
                expected_generation: generation,
            },
        )
        .await
        .expect("seal wave")
}

async fn stop(daemon: &AkortDaemon, agent: &str) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::StopAgentRequest {
                meta: meta(entity(agent), 0),
                turn_id: String::new(),
            },
        )
        .await
        .expect("stop agent")
}

fn wave(daemon: &AkortDaemon, wave_id: &str) -> v1::Wave {
    daemon.read(|s| s.get::<v1::Wave>(wave_id).cloned().expect("wave row"))
}

/// Send intents (any state) whose continuation names this wave's wake.
fn wave_wakes(daemon: &AkortDaemon, wave_id: &str) -> i64 {
    count(
        daemon,
        &format!(
            "SELECT COUNT(*) FROM outbox WHERE kind = 'send_agent'
             AND CAST(payload AS TEXT) LIKE '%Wave {wave_id} finished%'"
        ),
    )
}

/// `(intent_key, payload)` of the agent's Send intents in `state`.
fn sends(daemon: &AkortDaemon, agent: &str, state: &str) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    let mut stmt = conn
        .prepare(
            "SELECT intent_key, CAST(payload AS TEXT) FROM outbox
             WHERE kind = 'send_agent' AND target_id = ?1 AND state = ?2 ORDER BY created_cursor",
        )
        .expect("prepare");
    stmt.query_map([agent, state], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn wake_record(daemon: &AkortDaemon, wave_id: &str) -> Option<akort_daemon::state::WakeRecord> {
    daemon.read(|s| s.internal.wave_meta[wave_id].wake_pending.clone())
}

struct AckRunner;

impl akort_daemon::AgentRunner for AckRunner {
    fn dispatch(
        &self,
        intent: akort_daemon::mission::AgentDispatch,
    ) -> akort_daemon::Io<'_, Result<akort_daemon::DispatchAck, akort_daemon::mission::DispatchError>>
    {
        Box::pin(async move {
            Ok(akort_daemon::DispatchAck::new(format!(
                "ack:{}",
                intent.intent_key
            )))
        })
    }
}

/// Stops `member` while the runtime holds a claimed Send, so its wake is queued against the pre-dispatch fence.
struct MidDispatchRunner {
    daemon: Arc<AkortDaemon>,
    member: String,
}

impl akort_daemon::AgentRunner for MidDispatchRunner {
    fn dispatch(
        &self,
        intent: akort_daemon::mission::AgentDispatch,
    ) -> akort_daemon::Io<'_, Result<akort_daemon::DispatchAck, akort_daemon::mission::DispatchError>>
    {
        Box::pin(async move {
            assert_accepted(&stop(&self.daemon, &self.member).await);
            Ok(akort_daemon::DispatchAck::new(format!(
                "ack:{}",
                intent.intent_key
            )))
        })
    }
}

/// A sealed one-member wave under `parent`; returns `(wave_id, member)`.
async fn sealed_wave(daemon: &AkortDaemon, parent: &str) -> (String, String) {
    let id = v7();
    assert_accepted(&open_wave(daemon, &id, parent, None).await);
    let member = spawn_ok(daemon, parent, Some((&id, 1))).await;
    assert_accepted(&seal(daemon, &id, 1).await);
    (id, member)
}

/// A parent spawned through the scheduler, so its `child_count` tracks its wave members.
async fn wave_parent(daemon: &AkortDaemon) -> String {
    spawn_ok(daemon, ids::AGENT_COORDINATOR, None).await
}

#[tokio::test]
async fn wave_ids_are_uuid_v7_and_generation_cas_blocks_aba() {
    let (_dir, daemon) = seeded_with_pool("wave-aba").await;
    let parent = wave_parent(&daemon).await;

    let v4 = "550e8400-e29b-41d4-a716-446655440000";
    assert_rejected(
        &open_wave(&daemon, v4, &parent, None).await,
        v1::IssueCode::InvalidArgument,
    );
    let id = v7();
    assert_accepted(&open_wave(&daemon, &id, &parent, None).await);
    assert_rejected(
        &open_wave(&daemon, &id, &parent, None).await,
        v1::IssueCode::RevisionConflict,
    );

    spawn_ok(&daemon, &parent, Some((&id, 1))).await;
    assert_rejected(
        &seal(&daemon, &id, 0).await,
        v1::IssueCode::RevisionConflict,
    );
    assert_accepted(&seal(&daemon, &id, 1).await);
    assert_eq!(wave(&daemon, &id).generation, 2);
    assert_rejected(
        &seal(&daemon, &id, 1).await,
        v1::IssueCode::RevisionConflict,
    );
    assert_rejected(&seal(&daemon, &id, 2).await, v1::IssueCode::GateBlocked);
    assert_rejected(
        &spawn(&daemon, &parent, Some((&id, 1))).await,
        v1::IssueCode::RevisionConflict,
    );
    assert_rejected(
        &spawn(&daemon, &parent, Some((&id, 2))).await,
        v1::IssueCode::GateBlocked,
    );
    shutdown(daemon);
}

#[tokio::test]
async fn unsealed_wave_never_fires_and_seal_arms_exactly_one_wake() {
    let (_dir, daemon) = seeded_with_pool("wave-seal-once").await;
    let parent = wave_parent(&daemon).await;
    let id = v7();
    assert_accepted(&open_wave(&daemon, &id, &parent, None).await);
    let a = spawn_ok(&daemon, &parent, Some((&id, 1))).await;
    let b = spawn_ok(&daemon, &parent, Some((&id, 1))).await;
    assert_accepted(&stop(&daemon, &a).await);
    assert_accepted(&stop(&daemon, &b).await);

    let unsealed = wave(&daemon, &id);
    assert_eq!(unsealed.finished_count, 2);
    assert!(unsealed.wake_receipt.is_none(), "ALL fired while unsealed");
    assert_eq!(wave_wakes(&daemon, &id), 0);

    assert_accepted(&seal(&daemon, &id, 1).await);
    let fired = wave(&daemon, &id);
    let receipt = fired.wake_receipt.expect("wake receipt");
    let results = receipt.result.expect("child results ref").id;
    assert!(daemon.read(|s| s.get::<v1::Artifact>(&results).is_some()));
    let body = daemon.read(|s| {
        s.get::<v1::Chunk>(&format!("{results}/0"))
            .map(|c| String::from_utf8(c.data.clone()).expect("utf8"))
            .expect("results chunk")
    });
    assert!(body.contains(&a) && body.contains(&b), "{body}");
    assert_eq!(wave_wakes(&daemon, &id), 1);

    // Re-running the barrier (resume, re-stop) never adds a second wake for this generation.
    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::ResumeAgentRequest {
                    meta: meta(entity(&a), 0),
                    ..Default::default()
                },
            )
            .await
            .expect("resume member"),
    );
    assert_accepted(&stop(&daemon, &a).await);
    assert_eq!(wave_wakes(&daemon, &id), 1);
    shutdown(daemon);
}

#[tokio::test]
async fn parked_wake_is_delivered_once_on_parent_resume() {
    let (_dir, daemon) = seeded_with_pool("wave-park").await;
    let parent = wave_parent(&daemon).await;
    let id = v7();
    assert_accepted(&open_wave(&daemon, &id, &parent, None).await);
    let member = spawn_ok(&daemon, &parent, Some((&id, 1))).await;
    assert_accepted(&seal(&daemon, &id, 1).await);
    assert_accepted(&stop(&daemon, &parent).await);
    assert_accepted(&stop(&daemon, &member).await);

    assert!(wave(&daemon, &id).wake_receipt.is_some());
    assert_eq!(wave_wakes(&daemon, &id), 0);
    assert_eq!(
        wake_record(&daemon, &id).map(|r| r.receipt_ref),
        Some(String::new())
    );

    let resume = || v1::ResumeAgentRequest {
        meta: meta(entity(&parent), 0),
        ..Default::default()
    };
    assert_accepted(&daemon.submit(&owner(), resume()).await.expect("resume"));
    assert_eq!(wave_wakes(&daemon, &id), 1);
    let carrier = sends(&daemon, &parent, "pending")[0].0.clone();
    assert_eq!(
        wake_record(&daemon, &id).map(|r| r.receipt_ref),
        Some(carrier)
    );

    // Stop closes the undelivered carrier; the record survives and the next resume re-delivers it.
    assert_accepted(&stop(&daemon, &parent).await);
    assert!(sends(&daemon, &parent, "pending").is_empty());
    assert_accepted(
        &daemon
            .submit(&owner(), resume())
            .await
            .expect("resume again"),
    );
    assert_eq!(wave_wakes(&daemon, &id), 2);
    assert_eq!(sends(&daemon, &parent, "pending").len(), 1);

    let report = daemon.drain_agent_outbox(&AckRunner).await.expect("drain");
    assert_eq!(report.settled, 1);
    assert!(
        wake_record(&daemon, &id).is_none(),
        "delivered on turn start"
    );
    assert_accepted(&stop(&daemon, &parent).await);
    assert_accepted(
        &daemon
            .submit(&owner(), resume())
            .await
            .expect("resume after delivery"),
    );
    assert_eq!(
        wave_wakes(&daemon, &id),
        2,
        "a delivered wake is never re-sent"
    );
    shutdown(daemon);
}

#[tokio::test]
async fn two_waves_released_on_one_resume_share_one_dispatch() {
    let (_dir, daemon) = seeded_with_pool("wave-two-on-resume").await;
    let parent = wave_parent(&daemon).await;
    let (w1, m1) = sealed_wave(&daemon, &parent).await;
    let (w2, m2) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &parent).await);
    assert_accepted(&stop(&daemon, &m1).await);
    assert_accepted(&stop(&daemon, &m2).await);
    assert_eq!((wave_wakes(&daemon, &w1), wave_wakes(&daemon, &w2)), (0, 0));

    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::ResumeAgentRequest {
                    meta: meta(entity(&parent), 0),
                    ..Default::default()
                },
            )
            .await
            .expect("resume"),
    );
    let pending = sends(&daemon, &parent, "pending");
    assert_eq!(pending.len(), 1, "one continuation for both waves");
    assert!(pending[0].1.contains(&w1) && pending[0].1.contains(&w2));

    let generation = daemon
        .active_turn_generation(&parent)
        .expect("turn generation");
    let report = daemon.drain_agent_outbox(&AckRunner).await.expect("drain");
    assert_eq!(report.settled, 1);
    assert!(wake_record(&daemon, &w1).is_none() && wake_record(&daemon, &w2).is_none());
    assert_eq!(daemon.active_turn_generation(&parent), Some(generation + 1));
    shutdown(daemon);
}

#[tokio::test]
async fn wakes_queued_across_txs_and_mid_dispatch_never_go_stale() {
    let (_dir, daemon) = seeded_with_pool("wave-fence").await;
    let parent = wave_parent(&daemon).await;
    let (w1, m1) = sealed_wave(&daemon, &parent).await;
    let (w2, m2) = sealed_wave(&daemon, &parent).await;
    let (w3, m3) = sealed_wave(&daemon, &parent).await;

    // Two barriers fired in separate commits merge into the one pending continuation.
    assert_accepted(&stop(&daemon, &m1).await);
    assert_accepted(&stop(&daemon, &m2).await);
    let pending = sends(&daemon, &parent, "pending");
    assert_eq!(pending.len(), 1);
    assert!(pending[0].1.contains(&w1) && pending[0].1.contains(&w2));

    // The third fires while that continuation is claimed, so it is queued against the old fence.
    let runner = MidDispatchRunner {
        daemon: daemon.clone(),
        member: m3,
    };
    let report = daemon.drain_agent_outbox(&runner).await.expect("drain");
    assert_eq!(report.settled, 1);
    assert_eq!(sends(&daemon, &parent, "pending").len(), 1);
    let report = daemon
        .drain_agent_outbox(&AckRunner)
        .await
        .expect("drain re-fenced");
    assert_eq!(
        report.settled, 1,
        "re-fenced wake dispatches instead of failing STALE_TURN"
    );
    for id in [&w1, &w2, &w3] {
        assert!(wake_record(&daemon, id).is_none(), "{id} delivered");
    }
    assert!(sends(&daemon, &parent, "pending").is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn restart_delivers_a_wake_parked_for_a_done_parent() {
    let (_dir, daemon) = seeded_with_pool("wave-done-restart").await;
    let parent = wave_parent(&daemon).await;
    let (id, member) = sealed_wave(&daemon, &parent).await;
    let done = parent.clone();
    daemon
        .host(move |tx| {
            let mut agent = tx.get::<v1::Agent>(&done).cloned().expect("parent");
            agent.state = Some(v1::AgentState::Done as i32);
            tx.put(agent);
            Ok(())
        })
        .await
        .expect("host")
        .expect("parent done");
    assert_accepted(&stop(&daemon, &member).await);
    assert_eq!(wave_wakes(&daemon, &id), 0, "parked for a Done parent");

    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::RestartAgentRequest {
                    meta: meta(entity(&parent), 0),
                    context_policy: Some(v1::ContextPolicy::Keep as i32),
                },
            )
            .await
            .expect("restart"),
    );
    assert_eq!(wave_wakes(&daemon, &id), 1);
    let report = daemon.drain_agent_outbox(&AckRunner).await.expect("drain");
    assert!(report.settled >= 1);
    assert!(wake_record(&daemon, &id).is_none());
    shutdown(daemon);
}

#[tokio::test]
async fn require_excuse_sees_the_explicit_stop_it_is_evaluated_for() {
    let (_dir, daemon) = seeded_with_pool("wave-excuse").await;
    let parent = wave_parent(&daemon).await;
    let id = v7();
    let opened = daemon
        .submit(
            &owner(),
            v1::OpenWaveRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                wave_id: id.clone(),
                parent_id: parent.clone(),
                rule: Some(v1::WaveRule::All as i32),
                expected_count: Some(1),
                failure_policy: Some(v1::WaveFailurePolicy::RequireExcuse as i32),
            },
        )
        .await
        .expect("open");
    assert_accepted(&opened);
    let member = spawn_ok(&daemon, &parent, Some((&id, 1))).await;
    assert_accepted(&stop(&daemon, &member).await);
    let results = wave(&daemon, &id)
        .wake_receipt
        .and_then(|r| r.result)
        .expect("fired")
        .id;
    let body = daemon.read(|s| {
        String::from_utf8(
            s.get::<v1::Chunk>(&format!("{results}/0"))
                .expect("chunk")
                .data
                .clone(),
        )
        .expect("utf8")
    });
    assert!(body.contains("\"outcome\":\"unsatisfied\""), "{body}");
    shutdown(daemon);
}

#[tokio::test]
async fn turn_boundary_keeps_a_queued_wave_wake_dispatchable() {
    let (_dir, daemon) = seeded_with_pool("wave-turn-boundary").await;
    let parent = wave_parent(&daemon).await;
    let pin_agent = parent.clone();
    daemon
        .host(move |tx| {
            let generation = akort_daemon::mcp::auth::next_pin_generation(tx, &pin_agent, 1)?;
            tx.put(v1::Pin {
                r#ref: Some(tx.make_ref("pins", &pin_agent, generation)),
                agent_id: pin_agent.clone(),
                generation,
                ..Default::default()
            });
            Ok(())
        })
        .await
        .expect("host")
        .expect("pin");
    let (id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    assert_eq!(sends(&daemon, &parent, "pending").len(), 1);

    end_turn(&daemon, &parent).await.expect("turn boundary");
    assert_eq!(
        sends(&daemon, &parent, "pending").len(),
        1,
        "turn end neither closes nor forks it"
    );
    let report = daemon.drain_agent_outbox(&AckRunner).await.expect("drain");
    assert_eq!(report.settled, 1);
    assert!(wake_record(&daemon, &id).is_none());
    shutdown(daemon);
}

#[tokio::test]
async fn empty_or_zero_count_waves_never_seal_and_armed_waves_auto_seal() {
    let (_dir, daemon) = seeded_with_pool("wave-empty").await;
    let parent = wave_parent(&daemon).await;
    assert_rejected(
        &open_wave(&daemon, &v7(), &parent, Some(0)).await,
        v1::IssueCode::InvalidArgument,
    );
    let empty = v7();
    assert_accepted(&open_wave(&daemon, &empty, &parent, None).await);
    assert_rejected(
        &seal(&daemon, &empty, 1).await,
        v1::IssueCode::InvalidArgument,
    );
    assert!(!wave(&daemon, &empty).sealed);

    let armed = v7();
    assert_accepted(&open_wave(&daemon, &armed, &parent, Some(2)).await);
    spawn_ok(&daemon, &parent, Some((&armed, 1))).await;
    assert!(!wave(&daemon, &armed).sealed);
    spawn_ok(&daemon, &parent, Some((&armed, 1))).await;
    let sealed = wave(&daemon, &armed);
    assert!(sealed.sealed);
    assert_eq!((sealed.generation, sealed.required_count), (2, 2));
    assert_rejected(
        &spawn(&daemon, &parent, Some((&armed, 2))).await,
        v1::IssueCode::GateBlocked,
    );
    assert_eq!(
        daemon.read(|s| s.internal.wave_meta[&armed].member_count),
        2
    );
    shutdown(daemon);
}

#[tokio::test]
async fn failing_terminal_hook_rolls_back_the_state_change() {
    let (_dir, daemon) = seeded_with_pool("wave-rollback").await;
    let parent = wave_parent(&daemon).await;
    let id = v7();
    assert_accepted(&open_wave(&daemon, &id, &parent, None).await);
    let member = spawn_ok(&daemon, &parent, Some((&id, 1))).await;
    assert_accepted(&seal(&daemon, &id, 1).await);
    let gone = parent.clone();
    daemon
        .host(move |tx| {
            tx.remove::<v1::Agent>(&gone);
            Ok(())
        })
        .await
        .expect("host")
        .expect("drop parent row");

    assert_rejected(&stop(&daemon, &member).await, v1::IssueCode::NotFound);
    let state = daemon.read(|s| s.get::<v1::Agent>(&member).and_then(|a| a.state));
    assert_eq!(state, Some(v1::AgentState::Queued as i32));
    let after = wave(&daemon, &id);
    assert_eq!(after.finished_count, 0);
    assert!(after.wake_receipt.is_none());
    shutdown(daemon);
}

async fn agent_actor(daemon: &AkortDaemon, token: &str, agent: &str, role: &str) -> Actor {
    let pin_agent = agent.to_owned();
    let pin_generation = daemon
        .host(move |tx| {
            if let Some(pin) = tx.get::<v1::Pin>(&pin_agent) {
                return Ok(pin.generation);
            }
            let generation = akort_daemon::mcp::auth::next_pin_generation(tx, &pin_agent, 1)?;
            let pin_ref = tx.make_ref("pins", &pin_agent, generation);
            tx.put(v1::Pin {
                r#ref: Some(pin_ref.clone()),
                agent_id: pin_agent.clone(),
                generation,
                ..Default::default()
            });
            if let Some(mut row) = tx.get::<v1::Agent>(&pin_agent).cloned() {
                row.pin_ref = Some(pin_ref);
                tx.put(row);
            }
            Ok(generation)
        })
        .await
        .expect("host")
        .expect("pin");
    let owner_epoch = daemon.read(|s| {
        s.internal
            .missions
            .get(ids::MISSION_LIVE)
            .map_or(1, |m| m.owner_epoch)
    });
    let bearer = format!("akort-agent:{token}:a1b2c3d4e5f60718293a4b5c6d7e8f90");
    let digest = akort_daemon::authz::token_digest_hex(&bearer);
    let (token, agent, role) = (token.to_owned(), agent.to_owned(), role.to_owned());
    daemon
        .host(move |tx| {
            tx.sql
                .execute(
                    "INSERT INTO agent_tokens (token_id, agent_id, role_key, mission_id, owner_epoch, pin_generation, secret_digest, revoked)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    rusqlite::params![
                        token,
                        agent,
                        role,
                        ids::MISSION_LIVE,
                        owner_epoch as i64,
                        pin_generation as i64,
                        digest
                    ],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("token");
    daemon
        .authenticate_request(None, None, Some(&bearer), PeerTransport::UnixSocket)
        .await
        .expect("authenticate agent")
}

async fn set_watcher(
    daemon: &AkortDaemon,
    actor: &Actor,
    watcher_id: &str,
    action: v1::WatcherAction,
) -> Result<v1::Receipt, tonic::Status> {
    daemon
        .submit(
            actor,
            v1::SetWatcherRequest {
                meta: as_actor(
                    actor,
                    v1::Target {
                        mission_id: Some(ids::MISSION_LIVE.into()),
                        ..entity(watcher_id)
                    },
                ),
                rule_ref: None,
                action: Some(action as i32),
            },
        )
        .await
}

fn as_actor(actor: &Actor, target: v1::Target) -> Option<v1::CommandMeta> {
    let mut command = meta(target, 0);
    if let Some(m) = command.as_mut() {
        m.device_id = actor.device.clone();
    }
    command
}

fn now0() -> DateTime<Utc> {
    akort_daemon::fixture::at(11, 0)
}

fn runs(daemon: &AkortDaemon, watcher_id: &str) -> Vec<(String, String, String)> {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    let mut stmt = conn
        .prepare(
            "SELECT run_id, trigger_key, state FROM watcher_runs WHERE watcher_id = ?1 ORDER BY started_at, run_id",
        )
        .expect("prepare");
    stmt.query_map([watcher_id], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })
    .expect("query")
    .collect::<Result<_, _>>()
    .expect("rows")
}

async fn add_watcher(daemon: &AkortDaemon, watcher_id: &'static str, root: &'static str) {
    daemon
        .host(move |tx| {
            tx.put(v1::Watcher {
                r#ref: Some(tx.make_ref("watchers", watcher_id, 1)),
                rule_ref: Some(tx.make_ref("watch_rules", &format!("rule-{watcher_id}"), 1)),
                root_id: root.into(),
                enabled: true,
                last_run_at: None,
                generation: 1,
            });
            Ok(())
        })
        .await
        .expect("host")
        .expect("watcher");
}

#[tokio::test]
async fn independent_watchers_share_a_trigger_key_without_colliding() {
    let (_dir, daemon) = seeded("watchers-shared-key");
    add_watcher(&daemon, "watcher-b", ids::AGENT_CLIENT).await;
    for id in [ids::WATCHER_PRS, "watcher-b"] {
        set_watcher(&daemon, &owner(), id, v1::WatcherAction::Enable)
            .await
            .map(|r| assert_accepted(&r))
            .expect("enable");
    }
    run_due(&daemon, now0()).await.expect("run due");
    let a = runs(&daemon, ids::WATCHER_PRS);
    let b = runs(&daemon, "watcher-b");
    assert_eq!((a.len(), b.len()), (1, 1));
    assert_eq!(a[0].1, b[0].1, "same slot, same trigger key");
    assert_eq!((a[0].2.as_str(), b[0].2.as_str()), ("woken", "woken"));
    for run in [&a[0], &b[0]] {
        let key = run_intent_key(&run.0);
        assert_eq!(
            count(
                &daemon,
                &format!("SELECT COUNT(*) FROM outbox WHERE intent_key = '{key}'")
            ),
            1
        );
    }

    run_due(&daemon, now0()).await.expect("not due again");
    assert_eq!(runs(&daemon, ids::WATCHER_PRS).len(), 1);
    run_due(&daemon, now0() + Duration::minutes(31))
        .await
        .expect("quiet run");
    let quiet = runs(&daemon, ids::WATCHER_PRS);
    assert_eq!(quiet.len(), 2);
    assert_eq!(quiet[1].2, "quiet");
    shutdown(daemon);
}

#[tokio::test]
async fn disable_and_remove_fence_a_late_notify_as_stale_turn() {
    let (_dir, daemon) = seeded("watchers-fence");
    set_watcher(
        &daemon,
        &owner(),
        ids::WATCHER_PRS,
        v1::WatcherAction::Enable,
    )
    .await
    .map(|r| assert_accepted(&r))
    .expect("enable");
    run_due(&daemon, now0()).await.expect("run due");
    let trigger = runs(&daemon, ids::WATCHER_PRS)[0].1.clone();
    let watcher = agent_actor(&daemon, "tok-watch", ids::AGENT_PR_WATCH, "watcher").await;
    let notify = |generation: u64, key: &str| v1::NotifyWatcherParentRequest {
        meta: as_actor(&watcher, mission(ids::MISSION_LIVE)),
        watcher_id: ids::WATCHER_PRS.into(),
        watcher_generation: generation,
        trigger_key: trigger.clone(),
        notification_idempotency_key: key.into(),
        result_ref: None,
    };

    let first = daemon
        .submit(&watcher, notify(1, "n-1"))
        .await
        .expect("notify");
    assert_accepted(&first);
    let replay = daemon
        .submit(&watcher, notify(1, "n-1"))
        .await
        .expect("replay");
    assert_eq!(replay.result, first.result);
    assert_rejected(
        &daemon
            .submit(&watcher, notify(1, "n-2"))
            .await
            .expect("other key"),
        v1::IssueCode::IdempotencyConflict,
    );
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM outbox WHERE intent_key LIKE 'watcher_notify:%'"
        ),
        1
    );

    set_watcher(
        &daemon,
        &owner(),
        ids::WATCHER_PRS,
        v1::WatcherAction::Disable,
    )
    .await
    .map(|r| assert_accepted(&r))
    .expect("disable");
    assert_rejected(
        &daemon
            .submit(&watcher, notify(1, "late"))
            .await
            .expect("late"),
        v1::IssueCode::StaleTurn,
    );

    set_watcher(
        &daemon,
        &owner(),
        ids::WATCHER_PRS,
        v1::WatcherAction::Remove,
    )
    .await
    .map(|r| assert_accepted(&r))
    .expect("remove");
    let tomb = daemon.read(|s| s.internal.removed_watcher_targets[ids::WATCHER_PRS].clone());
    assert_eq!(
        (tomb.generation, tomb.mission_id.as_str()),
        (3, ids::MISSION_LIVE)
    );
    assert_rejected(
        &daemon
            .submit(&watcher, notify(2, "after-remove"))
            .await
            .expect("tombstoned notify reaches decide"),
        v1::IssueCode::StaleTurn,
    );
    shutdown(daemon);
}

#[tokio::test]
async fn non_root_set_watcher_is_permission_denied() {
    let (_dir, daemon) = seeded("watchers-non-root");
    let lead = agent_actor(&daemon, "tok-lead", ids::AGENT_CLIENT, "lead").await;
    let denied = set_watcher(&daemon, &lead, ids::WATCHER_PRS, v1::WatcherAction::Disable)
        .await
        .expect_err("lead may not set watchers");
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);
    shutdown(daemon);
}

#[tokio::test]
async fn stranded_claims_recover_from_the_outbox_outcome() {
    let (_dir, daemon) = seeded("watchers-stranded");
    set_watcher(
        &daemon,
        &owner(),
        ids::WATCHER_PRS,
        v1::WatcherAction::Enable,
    )
    .await
    .map(|r| assert_accepted(&r))
    .expect("enable");
    run_due(&daemon, now0()).await.expect("run due");
    let run_id = runs(&daemon, ids::WATCHER_PRS)[0].0.clone();
    daemon
        .host(|tx| {
            tx.sql
                .execute(
                    "INSERT INTO watcher_runs (run_id, watcher_id, watcher_generation, trigger_key, state, started_at)
                     VALUES ('legacy-claim', 'watcher-prs', 1, 'slot:legacy', 'claimed', '2026-01-01T00:00:00Z')",
                    [],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("legacy claim");

    // Pending wake on a live agent: not stranded, even past the timeout.
    recover_stranded(&daemon, now0() + Duration::minutes(45))
        .await
        .expect("recover");
    let state = |d: &AkortDaemon, id: &str| {
        runs(d, ids::WATCHER_PRS)
            .into_iter()
            .find(|r| r.0 == id)
            .map(|r| r.2)
            .expect("run")
    };
    assert_eq!(state(&daemon, &run_id), "woken");
    assert_eq!(state(&daemon, "legacy-claim"), "expired");

    let key = run_intent_key(&run_id);
    daemon
        .host(move |tx| {
            tx.sql
                .execute(
                    "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
                    [&key],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("settle wake");
    recover_stranded(&daemon, now0() + Duration::minutes(10))
        .await
        .expect("within timeout");
    assert_eq!(state(&daemon, &run_id), "woken");
    let later = now0() + Duration::minutes(31);
    recover_stranded(&daemon, later).await.expect("recover");
    assert_eq!(state(&daemon, &run_id), "expired");

    run_due(&daemon, later).await.expect("re-run after expiry");
    let after = runs(&daemon, ids::WATCHER_PRS);
    assert_eq!(after.last().map(|r| r.2.as_str()), Some("woken"));
    shutdown(daemon);
}

#[tokio::test]
async fn watchers_enabled_before_upgrade_get_a_cursor_and_run() {
    let (_dir, daemon) = seeded("watchers-bootstrap");
    assert_eq!(count(&daemon, "SELECT COUNT(*) FROM watcher_cursors"), 0);
    run_due(&daemon, now0()).await.expect("run due");
    let claims = runs(&daemon, ids::WATCHER_PRS);
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].2, "woken");
    shutdown(daemon);
}

#[tokio::test]
async fn boot_pass_recovers_a_stranded_woken_claim_after_restart() {
    let dir = TestDir::new("watchers-boot");
    let daemon = open_seeded(&dir, clock());
    set_watcher(
        &daemon,
        &owner(),
        ids::WATCHER_PRS,
        v1::WatcherAction::Enable,
    )
    .await
    .map(|r| assert_accepted(&r))
    .expect("enable");
    run_due(&daemon, now0()).await.expect("run due");
    let run_id = runs(&daemon, ids::WATCHER_PRS)[0].0.clone();
    let wake_key: String = {
        let conn = rusqlite::Connection::open_with_flags(
            daemon.database_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open ledger");
        conn.query_row(
            "SELECT outcome FROM watcher_runs WHERE run_id = ?1",
            [&run_id],
            |row| row.get(0),
        )
        .expect("claim wake key")
    };
    assert_eq!(
        wake_key,
        run_intent_key(&run_id),
        "claim persists its wake key"
    );
    let settled = wake_key.clone();
    daemon
        .host(move |tx| {
            tx.sql
                .execute(
                    "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
                    [&settled],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("settle wake");
    shutdown(daemon);

    let later = Arc::new(akort_daemon::clock::ManualClock::new(
        now0() + Duration::minutes(45),
    ));
    let reopened = open_seeded(&dir, later);
    akort_daemon::maintenance::boot_pass(
        &reopened,
        &akort_daemon::plan_engine::verify::VerifyConfig::default(),
    )
    .await
    .expect("boot pass");
    assert_eq!(runs(&reopened, ids::WATCHER_PRS)[0].2, "expired");
    shutdown(reopened);
}
