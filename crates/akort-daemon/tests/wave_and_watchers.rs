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

/// Keys waiting in the agent's system inbox.
fn inbox(daemon: &AkortDaemon, agent: &str) -> Vec<String> {
    daemon.read(|s| {
        s.internal
            .agents
            .get(agent)
            .map(|meta| meta.system_inbox.iter().map(|w| w.key.clone()).collect())
            .unwrap_or_default()
    })
}

/// The agent's continuation carriers in `state`.
fn continuations(daemon: &AkortDaemon, agent: &str, state: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    let mut stmt = conn
        .prepare(
            "SELECT intent_key FROM outbox WHERE kind = 'send_agent' AND target_id = ?1
             AND intent_key LIKE 'system_carrier:%' AND state = ?2 ORDER BY created_cursor",
        )
        .expect("prepare");
    stmt.query_map([agent, state], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Acks every dispatch and records the input text the runtime received.
#[derive(Default)]
struct Recorder {
    texts: std::sync::Mutex<Vec<String>>,
    stop_during_dispatch: std::sync::Mutex<Option<(Arc<AkortDaemon>, String)>>,
    /// Dispatches that fail before the runtime receives anything.
    fail_unreceived: std::sync::Mutex<Option<FailMode>>,
}

#[derive(Clone, Copy)]
enum FailMode {
    /// Once: the claim survives (as a crash before receipt would leave it) and reconcile is uncertain.
    TransientOnce,
    /// Always: no turn-delivery path, as `runner.rs` reports today.
    NotExecuted,
}

impl Recorder {
    fn delivered(&self, needle: &str) -> usize {
        self.texts
            .lock()
            .expect("texts")
            .iter()
            .filter(|text| text.contains(needle))
            .count()
    }

    fn dispatches(&self) -> usize {
        self.texts.lock().expect("texts").len()
    }

    /// The `[system_inbox:…]` delivery key each dispatched text carried, in dispatch order.
    fn keys(&self) -> Vec<String> {
        self.texts
            .lock()
            .expect("texts")
            .iter()
            .filter_map(|text| {
                let start = text.find("[system_inbox:")?;
                let end = start + text[start..].find(']')?;
                Some(text[start..=end].to_owned())
            })
            .collect()
    }
}

/// Runs the maintenance retry `seconds` after the fixture clock.
async fn retry_at(daemon: &AkortDaemon, seconds: i64) {
    akort_daemon::mission::waves::retry_parked_inboxes(
        daemon,
        akort_daemon::fixture::at(10, 50) + Duration::seconds(seconds),
    )
    .await
    .expect("retry parked inboxes");
}

/// Pins `agent` (if unpinned) and records the end of its active turn.
async fn settle_turn(daemon: &AkortDaemon, agent: &str) {
    let pin_agent = agent.to_owned();
    daemon
        .host(move |tx| {
            if tx.get::<v1::Pin>(&pin_agent).is_some() {
                return Ok(());
            }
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
    end_turn(daemon, agent).await.expect("turn boundary");
}

impl akort_daemon::AgentRunner for Recorder {
    fn dispatch(
        &self,
        intent: akort_daemon::mission::AgentDispatch,
    ) -> akort_daemon::Io<'_, Result<akort_daemon::DispatchAck, akort_daemon::mission::DispatchError>>
    {
        Box::pin(async move {
            let mode = {
                let mut slot = self.fail_unreceived.lock().expect("mode");
                let mode = *slot;
                if matches!(mode, Some(FailMode::TransientOnce)) {
                    *slot = None;
                }
                mode
            };
            match mode {
                Some(FailMode::TransientOnce) => {
                    return Err(akort_daemon::mission::DispatchError::Transient(
                        "crashed before the runtime received it".into(),
                    ));
                }
                Some(FailMode::NotExecuted) => {
                    return Err(akort_daemon::mission::DispatchError::NotExecuted(
                        "no turn delivery".into(),
                    ));
                }
                None => {}
            }
            if let akort_daemon::mission::AgentDispatchAction::Send { payload_text } =
                &intent.action
            {
                self.texts.lock().expect("texts").push(payload_text.clone());
            }
            let stop = self.stop_during_dispatch.lock().expect("stop").take();
            if let Some((daemon, agent)) = stop {
                assert_accepted(&stop_agent(&daemon, &agent).await);
            }
            Ok(akort_daemon::DispatchAck::new(format!(
                "ack:{}",
                intent.intent_key
            )))
        })
    }
}

async fn stop_agent(daemon: &AkortDaemon, agent: &str) -> v1::Receipt {
    stop(daemon, agent).await
}

async fn resume(daemon: &AkortDaemon, agent: &str) {
    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::ResumeAgentRequest {
                    meta: meta(entity(agent), 0),
                    ..Default::default()
                },
            )
            .await
            .expect("resume"),
    );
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

fn wake_text(wave_id: &str) -> String {
    format!("Wave {wave_id} finished")
}

/// An owner Send already queued for `agent`, written as the outbox row `send` would leave.
async fn queue_user_send(daemon: &AkortDaemon, agent: &str, text: &'static str) {
    let agent = agent.to_owned();
    daemon
        .host(move |tx| {
            let thread_id = tx.get::<v1::Agent>(&agent).expect("agent").thread_id.clone();
            let generation = tx.internal_ref().agents[&agent].turn_generation + 1;
            let payload = serde_json::json!({
                "kind": "send",
                "agent_id": agent,
                "thread_id": thread_id,
                "turn_id": format!("turn-{agent}-user"),
                "turn_generation": generation,
                "payload_text": text,
                "command_id": "user-send-1",
                "actor": "owner",
                "device_id": "desktop-local",
                "target_bytes": [],
                "result_ref_bytes": [],
                "revision": generation,
            });
            tx.sql
                .execute(
                    "INSERT INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor)
                     VALUES ('user-send-1', 'send_agent', 'agents', ?1, ?2, 'pending', 0)",
                    rusqlite::params![agent, payload.to_string().into_bytes()],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("user send");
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
    assert!(inbox(&daemon, &parent).is_empty());

    assert_accepted(&seal(&daemon, &id, 1).await);
    let results = wave(&daemon, &id)
        .wake_receipt
        .and_then(|r| r.result)
        .expect("child results ref")
        .id;
    let body = daemon.read(|s| {
        s.get::<v1::Chunk>(&format!("{results}/0"))
            .map(|c| String::from_utf8(c.data.clone()).expect("utf8"))
            .expect("results chunk")
    });
    assert!(body.contains(&a) && body.contains(&b), "{body}");
    assert_eq!(inbox(&daemon, &parent), [format!("wave_wake:{id}:2")]);

    resume(&daemon, &a).await;
    assert_accepted(&stop(&daemon, &a).await);
    assert_eq!(
        inbox(&daemon, &parent).len(),
        1,
        "the barrier never fires twice"
    );
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    shutdown(daemon);
}

#[tokio::test]
async fn a_stopped_parent_holds_its_inbox_and_resume_delivers_exactly_once() {
    let (_dir, daemon) = seeded_with_pool("wave-park").await;
    let parent = wave_parent(&daemon).await;
    let (id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &parent).await);
    assert_accepted(&stop(&daemon, &member).await);
    assert_eq!(inbox(&daemon, &parent).len(), 1);
    assert!(
        continuations(&daemon, &parent, "pending").is_empty(),
        "held while stopped"
    );

    resume(&daemon, &parent).await;
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);
    // Stop cancels the undispatched carrier; the entry stays and resume mints the next generation's.
    assert_accepted(&stop(&daemon, &parent).await);
    assert!(continuations(&daemon, &parent, "pending").is_empty());
    assert_eq!(inbox(&daemon, &parent).len(), 1);
    resume(&daemon, &parent).await;
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);

    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    assert!(inbox(&daemon, &parent).is_empty());
    assert_accepted(&stop(&daemon, &parent).await);
    resume(&daemon, &parent).await;
    daemon.drain_agent_outbox(&rec).await.expect("drain again");
    assert_eq!(rec.delivered(&wake_text(&id)), 1, "never re-sent");
    shutdown(daemon);
}

#[tokio::test]
async fn two_waves_and_a_nudge_drain_in_one_turn() {
    let (_dir, daemon) = seeded_with_pool("wave-two-and-nudge").await;
    let parent = wave_parent(&daemon).await;
    let (w1, m1) = sealed_wave(&daemon, &parent).await;
    let (w2, m2) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &parent).await);
    assert_accepted(&stop(&daemon, &m1).await);
    assert_accepted(&stop(&daemon, &m2).await);
    let nudged = parent.clone();
    daemon
        .host(move |tx| {
            akort_daemon::mission::waves::enqueue_system_wake(
                tx,
                &nudged,
                "stage_nudge:test",
                "Required stage checks are still unmet.".into(),
                None,
            )
        })
        .await
        .expect("host")
        .expect("nudge");
    assert_eq!(inbox(&daemon, &parent).len(), 3);

    resume(&daemon, &parent).await;
    let rec = Recorder::default();
    let report = daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!((report.settled, rec.dispatches()), (1, 1), "one turn");
    for needle in [
        wake_text(&w1),
        wake_text(&w2),
        "stage checks are still unmet".into(),
    ] {
        assert_eq!(rec.delivered(&needle), 1, "{needle}");
    }
    assert!(inbox(&daemon, &parent).is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn a_user_send_and_a_wave_wake_claimed_together_are_both_delivered() {
    let (_dir, daemon) = seeded_with_pool("wave-user-send").await;
    let parent = wave_parent(&daemon).await;
    let (early, m1) = sealed_wave(&daemon, &parent).await;
    let (late, m2) = sealed_wave(&daemon, &parent).await;
    // A continuation is minted first, then an owner Send queues behind it.
    assert_accepted(&stop(&daemon, &m1).await);
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);
    queue_user_send(&daemon, &parent, "user says hello").await;
    // Older user Send first, wake second: the wake rides on the user's turn.
    assert_accepted(&stop(&daemon, &m2).await);

    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    // The user's turn adopted the frozen snapshot; the later wake waits for that turn to settle.
    assert_eq!(inbox(&daemon, &parent), [format!("wave_wake:{late}:2")]);
    settle_turn(&daemon, &parent).await;
    daemon
        .drain_agent_outbox(&rec)
        .await
        .expect("drain leftovers");
    assert_eq!(rec.delivered("user says hello"), 1);
    assert_eq!(rec.delivered(&wake_text(&early)), 1);
    assert_eq!(rec.delivered(&wake_text(&late)), 1);
    assert!(inbox(&daemon, &parent).is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn an_uncertain_carrier_is_redelivered_under_the_same_delivery_key() {
    let (_dir, daemon) = seeded_with_pool("wave-uncertain").await;
    let parent = wave_parent(&daemon).await;
    let (id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    let rec = Recorder::default();
    // The parent is stopped while its continuation is claimed, so the Send closes as outcome-unknown.
    *rec.stop_during_dispatch.lock().expect("stop") = Some((daemon.clone(), parent.clone()));
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    assert_eq!(inbox(&daemon, &parent).len(), 1, "uncertain never drains");

    resume(&daemon, &parent).await;
    daemon
        .drain_agent_outbox(&rec)
        .await
        .expect("drain after resume");
    assert_eq!(rec.delivered(&wake_text(&id)), 2, "at least once");
    let keys = rec.keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1], "both attempts carry one delivery key");
    assert!(inbox(&daemon, &parent).is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn a_crash_before_the_runtime_receives_the_wake_still_delivers_it() {
    let (_dir, daemon) = seeded_with_pool("wave-pre-receipt-crash").await;
    let parent = wave_parent(&daemon).await;
    let (id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    let rec = Recorder::default();
    *rec.fail_unreceived.lock().expect("mode") = Some(FailMode::TransientOnce);
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.dispatches(), 0, "the runtime never saw it");
    assert_eq!(
        continuations(&daemon, &parent, "claimed").len(),
        1,
        "claim survives the crash"
    );

    // Recovery cannot prove either outcome: the claim closes as uncertain and is resent after the backoff.
    daemon.drain_agent_outbox(&rec).await.expect("reconcile");
    assert_eq!(rec.dispatches(), 0, "no resend inside the reconcile pass");
    retry_at(&daemon, 31).await;
    daemon.drain_agent_outbox(&rec).await.expect("redeliver");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    assert!(inbox(&daemon, &parent).is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn a_not_executed_carrier_parks_the_inbox_until_a_backed_off_retry() {
    let (_dir, daemon) = seeded_with_pool("wave-not-executed").await;
    let parent = wave_parent(&daemon).await;
    let (id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    let rec = Recorder::default();
    *rec.fail_unreceived.lock().expect("mode") = Some(FailMode::NotExecuted);
    for _ in 0..3 {
        daemon.drain_agent_outbox(&rec).await.expect("drain");
    }
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM outbox WHERE intent_key LIKE 'system_carrier:%'"
        ),
        1,
        "no re-enqueue from the failure path"
    );
    assert_eq!(inbox(&daemon, &parent).len(), 1);

    let t0 = akort_daemon::fixture::at(10, 50);
    akort_daemon::mission::waves::retry_parked_inboxes(&daemon, t0 + Duration::seconds(10))
        .await
        .expect("retry before backoff");
    assert!(
        continuations(&daemon, &parent, "pending").is_empty(),
        "backoff holds"
    );
    akort_daemon::mission::waves::retry_parked_inboxes(&daemon, t0 + Duration::seconds(31))
        .await
        .expect("retry after backoff");
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);

    *rec.fail_unreceived.lock().expect("mode") = None;
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    shutdown(daemon);
}

#[tokio::test]
async fn a_drained_wake_notice_records_the_turn_that_delivered_it() {
    let (_dir, daemon) = seeded_with_pool("wave-drain-turn").await;
    let parent = wave_parent(&daemon).await;
    let (_id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    let notice = daemon.read(|s| {
        s.internal.agents[&parent].system_inbox[0]
            .transcript_id
            .clone()
    });
    let turn_of = |d: &AkortDaemon| {
        d.read(|s| {
            s.get::<v1::TranscriptItem>(&notice)
                .expect("notice")
                .turn_id
                .clone()
        })
    };
    assert_eq!(turn_of(&daemon), "");
    daemon
        .drain_agent_outbox(&Recorder::default())
        .await
        .expect("drain");
    let turn = daemon.read(|s| s.internal.agents[&parent].turn_id.clone());
    assert!(!turn.is_empty());
    assert_eq!(turn_of(&daemon), turn);
    shutdown(daemon);
}

#[tokio::test]
async fn an_answer_during_pause_continues_the_asker_on_resume() {
    let (_dir, daemon) = seeded_with_pool("answer-paused").await;
    let asker = spawn_ok(&daemon, ids::AGENT_COORDINATOR, None).await;
    let source = asker.clone();
    daemon
        .host(move |tx| {
            tx.put(v1::OwnerRequest {
                r#ref: Some(tx.make_ref("requests", "req-paused", 1)),
                source_id: source.clone(),
                blocking: true,
                body: Some(v1::owner_request::Body::Escalation(Default::default())),
                ..Default::default()
            });
            let mut agent = tx.get::<v1::Agent>(&source).cloned().expect("asker");
            agent.state = Some(v1::AgentState::NeedsYou as i32);
            tx.put(agent);
            Ok(())
        })
        .await
        .expect("host")
        .expect("request");
    let revision = daemon.read(|s| {
        s.get::<v1::Mission>(ids::MISSION_LIVE)
            .and_then(|m| m.r#ref.as_ref().map(|r| r.revision))
            .expect("mission")
    });
    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::PauseTreeRequest {
                    meta: meta(mission(ids::MISSION_LIVE), revision),
                },
            )
            .await
            .expect("pause"),
    );
    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::AnswerRequestRequest {
                    meta: meta(local(), 1),
                    request_id: "req-paused".into(),
                    answer: Some(v1::RequestAnswer {
                        answer: Some(v1::request_answer::Answer::CustomRef(v1::Ref {
                            kind: "notes".into(),
                            id: "go-ahead".into(),
                            ..Default::default()
                        })),
                    }),
                },
            )
            .await
            .expect("answer"),
    );
    assert_eq!(inbox(&daemon, &asker), ["request_answer:req-paused"]);
    assert!(
        continuations(&daemon, &asker, "pending").is_empty(),
        "held through the pause"
    );

    let revision = daemon.read(|s| {
        s.get::<v1::Mission>(ids::MISSION_LIVE)
            .and_then(|m| m.r#ref.as_ref().map(|r| r.revision))
            .expect("mission")
    });
    assert_accepted(
        &daemon
            .submit(
                &owner(),
                v1::ResumeTreeRequest {
                    meta: meta(mission(ids::MISSION_LIVE), revision),
                },
            )
            .await
            .expect("resume tree"),
    );
    assert_eq!(continuations(&daemon, &asker, "pending").len(), 1);
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered("Your request req-paused was answered"), 1);
    shutdown(daemon);
}

#[tokio::test]
async fn a_wake_queued_mid_dispatch_is_delivered_next_turn() {
    let (_dir, daemon) = seeded_with_pool("wave-mid-dispatch").await;
    let parent = wave_parent(&daemon).await;
    let (w1, m1) = sealed_wave(&daemon, &parent).await;
    let (w2, m2) = sealed_wave(&daemon, &parent).await;
    let (w3, m3) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &m1).await);
    assert_accepted(&stop(&daemon, &m2).await);
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);

    let rec = Recorder::default();
    *rec.stop_during_dispatch.lock().expect("stop") = Some((daemon.clone(), m3));
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    // The carrier froze only w1 at creation; later wakes wait for the next carrier after the turn settles.
    assert_eq!(
        inbox(&daemon, &parent),
        [format!("wave_wake:{w2}:2"), format!("wave_wake:{w3}:2")]
    );
    settle_turn(&daemon, &parent).await;
    daemon
        .drain_agent_outbox(&rec)
        .await
        .expect("drain next turn");
    for id in [&w1, &w2, &w3] {
        assert_eq!(rec.delivered(&wake_text(id)), 1, "{id}");
    }
    assert!(inbox(&daemon, &parent).is_empty());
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
    assert!(
        continuations(&daemon, &parent, "pending").is_empty(),
        "held for a Done parent"
    );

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
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    assert!(inbox(&daemon, &parent).is_empty());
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
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);

    end_turn(&daemon, &parent).await.expect("turn boundary");
    assert_eq!(inbox(&daemon, &parent).len(), 1, "turn end keeps the inbox");
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    daemon
        .drain_agent_outbox(&rec)
        .await
        .expect("drain leftovers");
    assert_eq!(rec.delivered(&wake_text(&id)), 1);
    assert!(inbox(&daemon, &parent).is_empty());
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

/// Runs the watcher agent's continuation so the run's wake leaves its inbox with a started turn.
async fn deliver_watcher_wake(daemon: &AkortDaemon, run_id: &str) {
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered("state changed"), 1, "watcher wake delivered");
    assert!(!inbox(daemon, ids::AGENT_PR_WATCH).contains(&run_intent_key(run_id)));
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
    assert_eq!(
        inbox(&daemon, ids::AGENT_PR_WATCH),
        [run_intent_key(&a[0].0)]
    );
    assert_eq!(inbox(&daemon, ids::AGENT_CLIENT), [run_intent_key(&b[0].0)]);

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
    let parent_wakes = inbox(&daemon, ids::AGENT_COORDINATOR)
        .into_iter()
        .filter(|key| key.starts_with("watcher_notify:"))
        .count();
    assert_eq!(parent_wakes, 1);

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

    deliver_watcher_wake(&daemon, &run_id).await;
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
    deliver_watcher_wake(&daemon, &run_id).await;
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

#[tokio::test]
async fn an_answer_at_revision_zero_is_unconditional_but_answers_once() {
    let (_dir, daemon) = seeded_with_pool("answer-rev-zero").await;
    let asker = spawn_ok(&daemon, ids::AGENT_COORDINATOR, None).await;
    let source = asker.clone();
    daemon
        .host(move |tx| {
            tx.put(v1::OwnerRequest {
                r#ref: Some(tx.make_ref("requests", "req-zero", 1)),
                source_id: source,
                blocking: true,
                body: Some(v1::owner_request::Body::Escalation(Default::default())),
                ..Default::default()
            });
            Ok(())
        })
        .await
        .expect("host")
        .expect("request");
    let answer = || v1::AnswerRequestRequest {
        meta: meta(local(), 0),
        request_id: "req-zero".into(),
        answer: Some(v1::RequestAnswer {
            answer: Some(v1::request_answer::Answer::CustomRef(v1::Ref {
                kind: "notes".into(),
                id: "ok".into(),
                ..Default::default()
            })),
        }),
    };
    assert_accepted(&daemon.submit(&owner(), answer()).await.expect("answer"));
    assert_rejected(
        &daemon
            .submit(&owner(), answer())
            .await
            .expect("second answer"),
        v1::IssueCode::RevisionConflict,
    );
    shutdown(daemon);
}

#[tokio::test]
async fn an_expired_watcher_run_withdraws_its_queued_wake() {
    let (_dir, daemon) = seeded("watchers-expire-withdraw");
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
    assert_accepted(&stop(&daemon, ids::AGENT_PR_WATCH).await);
    assert!(inbox(&daemon, ids::AGENT_PR_WATCH).contains(&run_intent_key(&run_id)));

    recover_stranded(&daemon, now0() + Duration::minutes(31))
        .await
        .expect("recover");
    assert_eq!(runs(&daemon, ids::WATCHER_PRS)[0].2, "expired");
    assert!(
        !inbox(&daemon, ids::AGENT_PR_WATCH).contains(&run_intent_key(&run_id)),
        "a stale watcher wake is never delivered after expiry"
    );
    shutdown(daemon);
}

/// How the scripted runtime answers one dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Ack,
    /// The claim survives (a lost ack); the next drain reconciles it.
    Transient,
    NotExecuted,
    Permanent,
}

/// A runtime that answers dispatches from a script (`Ack` once it runs out) and records what it was sent.
#[derive(Default)]
struct Scripted {
    script: std::sync::Mutex<std::collections::VecDeque<Answer>>,
    reconcile_not_executed: std::sync::atomic::AtomicBool,
    /// `(command_id, payload_text, answer)` per dispatch.
    sent: std::sync::Mutex<Vec<(String, String, Answer)>>,
    /// Stops this agent during the next dispatch, so its wake lands while the carrier is in flight.
    stop_during_dispatch: std::sync::Mutex<Option<(Arc<AkortDaemon>, String)>>,
}

impl Scripted {
    fn answering(answers: &[Answer]) -> Self {
        let runner = Self::default();
        runner.script.lock().expect("script").extend(answers);
        runner
    }

    fn sent(&self) -> Vec<(String, String, Answer)> {
        self.sent.lock().expect("sent").clone()
    }
}

impl akort_daemon::AgentRunner for Scripted {
    fn dispatch(
        &self,
        intent: akort_daemon::mission::AgentDispatch,
    ) -> akort_daemon::Io<'_, Result<akort_daemon::DispatchAck, akort_daemon::mission::DispatchError>>
    {
        Box::pin(async move {
            use akort_daemon::mission::DispatchError;
            let answer = self
                .script
                .lock()
                .expect("script")
                .pop_front()
                .unwrap_or(Answer::Ack);
            if let akort_daemon::mission::AgentDispatchAction::Send { payload_text } =
                &intent.action
            {
                self.sent.lock().expect("sent").push((
                    intent.command_id.clone(),
                    payload_text.clone(),
                    answer,
                ));
            }
            let stop = self.stop_during_dispatch.lock().expect("stop").take();
            if let Some((daemon, agent)) = stop {
                assert_accepted(&stop_agent(&daemon, &agent).await);
            }
            match answer {
                Answer::Ack => Ok(akort_daemon::DispatchAck::new(format!(
                    "ack:{}",
                    intent.intent_key
                ))),
                Answer::Transient => Err(DispatchError::Transient("lost ack".into())),
                Answer::NotExecuted => Err(DispatchError::NotExecuted("not executed".into())),
                Answer::Permanent => Err(DispatchError::Permanent("rejected".into())),
            }
        })
    }

    fn reconcile(
        &self,
        _intent_key: &str,
    ) -> akort_daemon::Io<
        '_,
        Result<akort_daemon::ReconcileOutcome, akort_daemon::mission::DispatchError>,
    > {
        let not_executed = self
            .reconcile_not_executed
            .load(std::sync::atomic::Ordering::Relaxed);
        Box::pin(async move {
            Ok(match not_executed {
                true => akort_daemon::ReconcileOutcome::NotExecuted,
                false => akort_daemon::ReconcileOutcome::Uncertain("unknown".into()),
            })
        })
    }
}

/// Every Send outbox row targeting `agent`, in any state.
fn send_rows(daemon: &AkortDaemon, agent: &str) -> i64 {
    count(
        daemon,
        &format!("SELECT COUNT(*) FROM outbox WHERE kind = 'send_agent' AND target_id = '{agent}'"),
    )
}

fn retry_at_ms(daemon: &AkortDaemon, agent: &str) -> Option<i64> {
    daemon.read(|s| s.internal.agents[agent].inbox_retry_at_ms)
}

async fn push_wake(daemon: &AkortDaemon, agent: &str, key: &str, text: &str) {
    let (agent, key, text) = (agent.to_owned(), key.to_owned(), text.to_owned());
    daemon
        .host(move |tx| {
            akort_daemon::mission::waves::enqueue_system_wake(tx, &agent, &key, text, None)
        })
        .await
        .expect("host")
        .expect("push wake");
}

#[tokio::test]
async fn a_reconciled_not_executed_carrier_backs_off_instead_of_redispatching() {
    let (_dir, daemon) = seeded_with_pool("carrier-reconciled-not-executed").await;
    let parent = wave_parent(&daemon).await;
    let (_, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    let runner = Scripted::answering(&[Answer::Transient; 4]);
    runner
        .reconcile_not_executed
        .store(true, std::sync::atomic::Ordering::Relaxed);

    for _ in 0..12 {
        daemon.drain_agent_outbox(&runner).await.expect("drain");
    }
    assert_eq!(runner.sent().len(), 1, "reconcile never redispatches");
    assert!(
        retry_at_ms(&daemon, &parent).is_some(),
        "parked with backoff"
    );
    assert_eq!(inbox(&daemon, &parent).len(), 1);

    retry_at(&daemon, 29).await;
    daemon.drain_agent_outbox(&runner).await.expect("drain");
    assert_eq!(runner.sent().len(), 1, "backoff holds");
    retry_at(&daemon, 31).await;
    for _ in 0..4 {
        daemon.drain_agent_outbox(&runner).await.expect("drain");
    }
    assert_eq!(runner.sent().len(), 2, "one dispatch per elapsed backoff");
    assert_eq!(send_rows(&daemon, &parent), 1);
    shutdown(daemon);
}

#[tokio::test]
async fn a_retry_resends_the_frozen_snapshot_and_its_ack_drains_only_that() {
    let (_dir, daemon) = seeded_with_pool("carrier-frozen-snapshot").await;
    let parent = wave_parent(&daemon).await;
    let (a, m1) = sealed_wave(&daemon, &parent).await;
    let (b, m2) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &m1).await);
    let runner = Scripted::answering(&[Answer::Transient]);
    *runner.stop_during_dispatch.lock().expect("stop") = Some((daemon.clone(), m2));
    daemon.drain_agent_outbox(&runner).await.expect("drain");
    assert_eq!(
        inbox(&daemon, &parent).len(),
        2,
        "B arrived while A was in flight"
    );

    daemon.drain_agent_outbox(&runner).await.expect("reconcile");
    assert_eq!(runner.sent().len(), 1, "uncertain backs off");
    retry_at(&daemon, 31).await;
    daemon.drain_agent_outbox(&runner).await.expect("resend");
    let sent = runner.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].0, sent[1].0, "the resend keeps A's delivery key");
    assert_eq!(sent[0].1, sent[1].1, "the resend is exactly A's snapshot");
    assert!(sent[1].1.contains(&wake_text(&a)));
    assert!(!sent[1].1.contains(&wake_text(&b)));
    assert_eq!(
        inbox(&daemon, &parent),
        [format!("wave_wake:{b}:2")],
        "the ack drains only A"
    );

    settle_turn(&daemon, &parent).await;
    daemon
        .drain_agent_outbox(&runner)
        .await
        .expect("next carrier");
    let sent = runner.sent();
    assert_eq!(sent.len(), 3);
    assert_ne!(sent[2].0, sent[0].0, "B travels under its own key");
    assert!(sent[2].1.contains(&wake_text(&b)) && !sent[2].1.contains(&wake_text(&a)));
    assert!(inbox(&daemon, &parent).is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn repeated_uncertain_and_permanent_failures_keep_one_carrier_row() {
    let (_dir, daemon) = seeded_with_pool("carrier-one-row").await;
    let parent = wave_parent(&daemon).await;
    let (id, member) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &member).await);
    let answers: Vec<Answer> = (0..12)
        .map(|i| match i % 3 {
            0 => Answer::Transient,
            1 => Answer::Permanent,
            _ => Answer::NotExecuted,
        })
        .collect();
    let runner = Scripted::answering(&answers);
    for round in 0..12 {
        daemon.drain_agent_outbox(&runner).await.expect("drain");
        daemon.drain_agent_outbox(&runner).await.expect("reconcile");
        retry_at(&daemon, 60 * 60 * (round + 1)).await;
        assert_eq!(send_rows(&daemon, &parent), 1, "round {round}");
    }
    assert_eq!(runner.sent().len(), 12);
    assert_eq!(inbox(&daemon, &parent).len(), 1);
    daemon.drain_agent_outbox(&runner).await.expect("drain");
    assert_eq!(runner.sent().last().map(|s| s.2), Some(Answer::Ack));
    assert!(inbox(&daemon, &parent).is_empty());
    assert_eq!(rec_count(&runner, &wake_text(&id)), 13);
    assert_eq!(send_rows(&daemon, &parent), 1);
    shutdown(daemon);
}

fn rec_count(runner: &Scripted, needle: &str) -> usize {
    runner
        .sent()
        .iter()
        .filter(|(_, text, _)| text.contains(needle))
        .count()
}

#[tokio::test]
async fn no_carrier_is_minted_while_the_previous_turn_is_unsettled() {
    let (_dir, daemon) = seeded_with_pool("carrier-unsettled-turn").await;
    let parent = wave_parent(&daemon).await;
    let (_first, m1) = sealed_wave(&daemon, &parent).await;
    let (second, m2) = sealed_wave(&daemon, &parent).await;
    assert_accepted(&stop(&daemon, &m1).await);
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    let previous = daemon.read(|s| s.internal.agents[&parent].clone());
    assert!(!previous.turn_settled);

    assert_accepted(&stop(&daemon, &m2).await);
    assert!(continuations(&daemon, &parent, "pending").is_empty());
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&second)), 0);
    assert_eq!(
        daemon.read(|s| s.internal.agents[&parent].turn_id.clone()),
        previous.turn_id
    );

    // The settle hook pends the next carrier itself; no maintenance tick runs here.
    settle_turn(&daemon, &parent).await;
    assert_eq!(continuations(&daemon, &parent, "pending").len(), 1);
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered(&wake_text(&second)), 1);
    assert_ne!(
        daemon.read(|s| s.internal.agents[&parent].turn_id.clone()),
        previous.turn_id
    );
    shutdown(daemon);
}

#[tokio::test]
async fn disable_then_reenable_never_delivers_an_old_generation_wake() {
    let (_dir, daemon) = seeded("watcher-old-generation");
    let watcher = ids::WATCHER_PRS;
    let actor = owner();
    let toggle = |action| set_watcher(&daemon, &actor, watcher, action);
    assert_accepted(&toggle(v1::WatcherAction::Enable).await.expect("enable"));
    run_due(&daemon, now0()).await.expect("run due");
    let run_id = runs(&daemon, watcher)[0].0.clone();
    assert!(inbox(&daemon, ids::AGENT_PR_WATCH).contains(&run_intent_key(&run_id)));

    assert_accepted(&toggle(v1::WatcherAction::Disable).await.expect("disable"));
    assert_eq!(runs(&daemon, watcher)[0].2, "expired");
    assert!(!inbox(&daemon, ids::AGENT_PR_WATCH).contains(&run_intent_key(&run_id)));
    assert_accepted(&toggle(v1::WatcherAction::Enable).await.expect("re-enable"));
    let rec = Recorder::default();
    daemon.drain_agent_outbox(&rec).await.expect("drain");
    assert_eq!(rec.delivered("generation 1): state changed"), 0);
    shutdown(daemon);
}

/// xorshift64: deterministic, so a failing seed replays.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// The body a payload delivered for its snapshot: everything after the `[system_inbox:…]` header.
fn snapshot_body(text: &str) -> &str {
    text.find("]\n\n").map_or("", |end| &text[end + 3..])
}

#[tokio::test]
async fn random_outcome_sequences_keep_one_row_a_frozen_snapshot_and_backoff() {
    const ANSWERS: [Answer; 4] = [
        Answer::Ack,
        Answer::Transient,
        Answer::NotExecuted,
        Answer::Permanent,
    ];
    let (mut drains, mut failed, mut resends) = (0, 0, 0);
    for seed in 1..=16u64 {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let (_dir, daemon) = seeded_with_pool(&format!("carrier-property-{seed}")).await;
        let parent = wave_parent(&daemon).await;
        let runner = Scripted::default();
        let mut pushed = 0;
        let mut clock_s = 0i64;
        // Set by a failed retirement; only a tick at or past its retry time clears it.
        let mut blocked = false;
        let mut keyed: std::collections::BTreeMap<String, String> = Default::default();
        for step in 0..30 {
            let ctx = format!("seed {seed} step {step}");
            match next(&mut rng) % 5 {
                0 | 1 => {
                    pushed += 1;
                    let key = format!("prop:{pushed}");
                    push_wake(&daemon, &parent, &key, &format!("wake body {key}.")).await;
                }
                2 => {
                    clock_s += (next(&mut rng) % 900) as i64;
                    retry_at(&daemon, clock_s).await;
                    let now_ms = (akort_daemon::fixture::at(10, 50) + Duration::seconds(clock_s))
                        .timestamp_millis();
                    if retry_at_ms(&daemon, &parent).is_none_or(|at| at <= now_ms) {
                        blocked = false;
                    }
                }
                3 => {
                    if !daemon.read(|s| s.internal.agents[&parent].turn_settled) {
                        settle_turn(&daemon, &parent).await;
                    }
                }
                _ => {
                    let answer = ANSWERS[(next(&mut rng) % 4) as usize];
                    runner.script.lock().expect("script").push_back(answer);
                    runner.reconcile_not_executed.store(
                        next(&mut rng) % 2 == 0,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    let before: Vec<(String, String)> = daemon.read(|s| {
                        s.internal.agents[&parent]
                            .system_inbox
                            .iter()
                            .map(|w| (w.key.clone(), w.text.clone()))
                            .collect()
                    });
                    let sent_before = runner.sent().len();
                    let reconciling = fresh_ack_pending(&daemon, &parent);
                    let failures_before = failures(&daemon, &parent);
                    daemon.drain_agent_outbox(&runner).await.expect("drain");
                    let sent = runner.sent();
                    let fresh = &sent[sent_before..];
                    assert!(fresh.len() <= 1, "{ctx}: one carrier dispatch per pass");
                    if !fresh.is_empty() {
                        assert!(
                            !reconciling,
                            "{ctx}: redispatched inside the reconcile pass"
                        );
                        assert!(!blocked, "{ctx}: dispatched inside backoff");
                    }
                    if failures(&daemon, &parent) > failures_before {
                        blocked = true;
                        failed += 1;
                    }
                    resends += fresh
                        .iter()
                        .filter(|(k, _, _)| keyed.contains_key(k))
                        .count();
                    runner.script.lock().expect("script").clear();
                    for (key, text, _) in fresh {
                        let body = snapshot_body(text).to_owned();
                        let first = keyed.entry(key.clone()).or_insert_with(|| body.clone());
                        assert_eq!(*first, body, "{ctx}: one key, one frozen snapshot");
                    }
                    let after = inbox(&daemon, &parent);
                    let drained: Vec<&(String, String)> =
                        before.iter().filter(|(k, _)| !after.contains(k)).collect();
                    if !drained.is_empty() {
                        drains += 1;
                        let acked = fresh
                            .iter()
                            .find(|(_, _, a)| *a == Answer::Ack)
                            .map(|(_, text, _)| snapshot_body(text).to_owned())
                            .unwrap_or_else(|| panic!("{ctx}: drained without an ack"));
                        for (_, text) in &drained {
                            assert!(acked.contains(text.as_str()), "{ctx}: drained ⊆ snapshot");
                        }
                        let acked_wakes = acked.split("\n\n").count();
                        assert_eq!(
                            drained.len(),
                            acked_wakes,
                            "{ctx}: an ack drains the snapshot"
                        );
                    }
                }
            }
            assert!(send_rows(&daemon, &parent) <= 1, "{ctx}: one carrier row");
        }
        shutdown(daemon);
    }
    assert!(
        drains > 0 && failed > 0 && resends > 0,
        "coverage: {drains} drains, {failed} failures, {resends} resends"
    );
}

fn failures(daemon: &AkortDaemon, agent: &str) -> u32 {
    daemon.read(|s| s.internal.agents[agent].inbox_failures)
}

/// Whether a carrier is still claimed (a lost ack awaiting reconciliation).
fn fresh_ack_pending(daemon: &AkortDaemon, agent: &str) -> bool {
    !continuations(daemon, agent, "claimed").is_empty()
}
