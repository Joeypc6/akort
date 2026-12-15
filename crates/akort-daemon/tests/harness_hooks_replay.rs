//! Wake inbox × transcript handoff: a hibernated lead resumed through a handoff replay gets each wake exactly once, via its Send payload.

mod common;

use std::sync::Arc;

use akort_daemon::fixture::ids;
use akort_daemon::harness::hibernation::Hibernator;
use akort_daemon::harness::memory::FakeSampler;
use akort_daemon::harness::pool::{
    AdapterRegistry, FakeAdapter, LaunchSpec, PoolError, RuntimeAdapter, RuntimeClass,
    SessionBinding, SessionKey, TurnRequest,
};
use akort_daemon::harness::runner::PoolRunner;
use akort_daemon::harness::session_store::{
    self as store, HandleState, LaunchMarker, SessionHandle,
};
use akort_daemon::harness::settle::TurnLedger;
use akort_daemon::harness::workspace::{LaunchSpecSource, WorkspaceError};
use akort_daemon::{AkortDaemon, v1};
use common::*;

struct Specs;

impl LaunchSpecSource for Specs {
    fn launch_spec(
        &self,
        _: &akort_daemon::state::DaemonState,
        _: &SessionKey,
    ) -> Result<LaunchSpec, WorkspaceError> {
        Ok(LaunchSpec::default())
    }
}

struct Rig {
    _dir: TestDir,
    daemon: Arc<AkortDaemon>,
    fake: Arc<FakeAdapter>,
    hibernator: Arc<Hibernator>,
    runner: PoolRunner,
    lead: String,
}

/// A lead whose warm Claude session is hibernated, so its next turn needs a native resume.
async fn rig(label: &str) -> Rig {
    let dir = TestDir::new(label);
    let daemon = open_seeded(&dir, clock());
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
    let lead = spawn_ok(&daemon, ids::AGENT_COORDINATOR, None).await;
    let fake = Arc::new(FakeAdapter::new("claude", RuntimeClass::Multiplexed));
    let key = SessionKey {
        agent_id: lead.clone(),
        harness_key: "claude".into(),
        provider_key: "anthropic".into(),
        account_key: "acct".into(),
    };
    let spec = LaunchSpec::default();
    let binding = SessionBinding::fresh(fake.prepare(&key, &spec).await.expect("prepare"));
    let launch = fake.spawn(&key, &spec, &binding).await.expect("spawn");
    let seeded = key.clone();
    store::write(&daemon, move |tx| {
        let mut agent = tx
            .get::<v1::Agent>(&seeded.agent_id)
            .cloned()
            .expect("lead");
        agent.state = Some(v1::AgentState::Waiting as i32);
        tx.put(agent);
        store::put_live_pin(tx, &seeded);
        store::put_handle(
            tx,
            &SessionHandle {
                key: seeded.clone(),
                external_session_id: Some(launch.external_session_id.clone()),
                state: HandleState::Warm,
                process_gen: 1,
                session_gen: binding.session_gen,
                resume_attempt_id: Some(binding.resume_attempt_id.clone()),
                launch_marker: LaunchMarker::Running,
                control_channel_uri: launch.control_channel_uri.clone(),
                process_group_token: None,
                session_bind_token: Some(launch.session_bind_token.clone()),
                last_delivered_ordinal: 0,
                last_activity_ms: 0,
                checkpoint_ref: None,
            },
        )
    })
    .await
    .expect("seed lead session");
    let registry = AdapterRegistry::empty().with(fake.clone() as Arc<dyn RuntimeAdapter>);
    let hibernator = Arc::new(
        Hibernator::new(
            daemon.clone(),
            Arc::new(FakeSampler::new(10.0)),
            clock(),
            Arc::new(akort_daemon::process::ProcfsHost),
        )
        .with_registry(&registry)
        .with_launch_specs(Arc::new(Specs)),
    );
    let runner = PoolRunner::new(
        daemon.clone(),
        &registry,
        hibernator.clone(),
        Arc::new(TurnLedger::new(daemon.clone())),
    );
    hibernator.hibernate(&key).await.expect("hibernate lead");
    // The native session cannot be resumed, so the gate's cold resume continues through a transcript handoff.
    fake.fail_next_launch(PoolError::ResumeUnsupported("no native resume".into()));
    Rig {
        _dir: dir,
        daemon,
        fake,
        hibernator,
        runner,
        lead,
    }
}

impl Rig {
    /// Drains the gated outbox until the runtime received a turn, letting gate-started resumes finish in between.
    async fn deliver(&self) -> TurnRequest {
        for _ in 0..8 {
            self.daemon
                .drain_agent_outbox_gated(&self.runner, self.hibernator.clone())
                .await
                .expect("drain");
            if let Some(turn) = self.fake.delivered_turns().into_iter().next() {
                return turn;
            }
            self.hibernator.join_resumes().await;
        }
        panic!(
            "no turn delivered; outbox: {:?}",
            outbox(&self.daemon, &self.lead)
        );
    }

    fn inbox_len(&self) -> usize {
        let lead = self.lead.clone();
        self.daemon.read(move |s| {
            s.internal
                .agents
                .get(&lead)
                .map_or(0, |m| m.system_inbox.len())
        })
    }
}

fn outbox(daemon: &AkortDaemon, agent: &str) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    let mut stmt = conn
        .prepare(
            "SELECT intent_key, state FROM outbox WHERE target_id = ?1 ORDER BY created_cursor",
        )
        .expect("prepare");
    stmt.query_map([agent], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// How often `needle` reaches the runtime across the replayed transcript and the turn's own input.
fn deliveries(turn: &TurnRequest, needle: &str) -> usize {
    let replayed = turn
        .replay
        .iter()
        .flat_map(|replay| &replay.messages)
        .filter(|message| message.text.contains(needle))
        .count();
    replayed + turn.text.matches(needle).count()
}

async fn spawn_ok(daemon: &AkortDaemon, parent: &str, wave: Option<(&str, u64)>) -> String {
    let receipt = daemon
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
        .expect("spawn");
    assert_accepted(&receipt);
    receipt.result.expect("agent ref").id
}

#[tokio::test]
async fn a_wave_finished_while_hibernated_is_delivered_once_through_a_handoff_resume() {
    let rig = rig("hooks-replay-wave").await;
    let wave_id = uuid::Uuid::now_v7().to_string();
    assert_accepted(
        &rig.daemon
            .submit(
                &owner(),
                v1::OpenWaveRequest {
                    meta: meta(mission(ids::MISSION_LIVE), 0),
                    wave_id: wave_id.clone(),
                    parent_id: rig.lead.clone(),
                    rule: Some(v1::WaveRule::All as i32),
                    expected_count: None,
                    failure_policy: Some(v1::WaveFailurePolicy::WaitAllTerminal as i32),
                },
            )
            .await
            .expect("open wave"),
    );
    let member = spawn_ok(&rig.daemon, &rig.lead, Some((&wave_id, 1))).await;
    assert_accepted(
        &rig.daemon
            .submit(
                &owner(),
                v1::SealWaveRequest {
                    meta: meta(mission(ids::MISSION_LIVE), 0),
                    wave_id: wave_id.clone(),
                    expected_generation: 1,
                },
            )
            .await
            .expect("seal"),
    );
    assert_accepted(
        &rig.daemon
            .submit(
                &owner(),
                v1::StopAgentRequest {
                    meta: meta(entity(&member), 0),
                    turn_id: String::new(),
                },
            )
            .await
            .expect("stop member"),
    );
    assert_eq!(rig.inbox_len(), 1, "the barrier queued one wake");

    let turn = rig.deliver().await;
    assert!(
        turn.replay.is_some(),
        "the resume continued via a transcript handoff"
    );
    let results = format!("wave-results-{wave_id}-");
    assert_eq!(deliveries(&turn, &format!("Wave {wave_id} finished")), 1);
    assert_eq!(deliveries(&turn, &results), 1, "child results named once");
    assert_eq!(rig.fake.delivered_turns().len(), 1);
    assert_eq!(rig.inbox_len(), 0, "the delivered wake left the inbox");
    shutdown(rig.daemon);
}

#[tokio::test]
async fn an_attachment_free_wake_is_not_replayed_alongside_its_send() {
    let rig = rig("hooks-replay-nudge").await;
    let lead = rig.lead.clone();
    rig.daemon
        .host(move |tx| {
            akort_daemon::mission::waves::enqueue_system_wake(
                tx,
                &lead,
                "stage_nudge:replay",
                "Required stage checks are still unmet.".into(),
                None,
            )
        })
        .await
        .expect("host")
        .expect("nudge");

    let turn = rig.deliver().await;
    assert!(
        turn.replay.is_some(),
        "the resume continued via a transcript handoff"
    );
    assert_eq!(deliveries(&turn, "stage checks are still unmet"), 1);
    assert_eq!(rig.inbox_len(), 0);
    shutdown(rig.daemon);
}

#[tokio::test]
async fn a_delivered_notice_replays_its_attachment_as_a_reference() {
    let rig = rig("hooks-replay-history").await;
    let lead = rig.lead.clone();
    rig.daemon
        .host(move |tx| {
            let thread_id = tx.get::<v1::Agent>(&lead).expect("lead").thread_id.clone();
            let ordinal = tx
                .rows::<v1::TranscriptItem>()
                .values()
                .filter(|item| item.thread_id == thread_id)
                .map(|item| item.ordinal)
                .max()
                .unwrap_or(0)
                + 1;
            let results = tx.make_ref("artifacts", "watch-results-old", 1);
            // A watcher report an earlier turn already carried, as `on_send_started` leaves it.
            tx.put(v1::TranscriptItem {
                r#ref: Some(tx.make_ref("transcript", "notice-old", 1)),
                thread_id,
                turn_id: "turn-earlier".into(),
                ordinal,
                body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
                    author_id: "system".into(),
                    text: "Watcher w-old reports. Result: artifacts watch-results-old.".into(),
                    continuation_ref: Some(results),
                    author_role: Some(v1::TranscriptSpeakerRole::TranscriptSpeakerSystem as i32),
                    author_label: Some("System".into()),
                })),
                ..Default::default()
            });
            akort_daemon::mission::waves::enqueue_system_wake(
                tx,
                &lead,
                "stage_nudge:history",
                "Required stage checks are still unmet.".into(),
                None,
            )
        })
        .await
        .expect("host")
        .expect("seed");

    let turn = rig.deliver().await;
    let replay = turn.replay.as_ref().expect("handoff replay");
    let historical: Vec<_> = replay
        .messages
        .iter()
        .filter(|message| message.text.contains("watch-results-old"))
        .collect();
    assert_eq!(
        historical.len(),
        1,
        "history replays once, as its reference"
    );
    assert!(historical[0].text.starts_with("Watcher w-old reports."));
    assert_eq!(deliveries(&turn, "stage checks are still unmet"), 1);
    shutdown(rig.daemon);
}

/// A watcher report carrying a sealed staged result bound to `bound_to` for `purpose`, already delivered by an earlier session; a later handoff must replay it as text.
async fn assert_delivered_staged_notice_replays_as_text(
    label: &str,
    purpose: v1::StagePurpose,
    bound_to: Option<&str>,
) {
    let rig = rig(label).await;
    let lead = rig.lead.clone();
    let bound_to = bound_to.unwrap_or(&rig.lead).to_owned();
    rig.daemon
        .host(move |tx| {
            let thread_id = tx.get::<v1::Agent>(&lead).expect("lead").thread_id.clone();
            let target = v1::Target {
                environment_id: tx.env.to_owned(),
                thread_id: Some(thread_id),
                entity_id: Some(bound_to),
                ..Default::default()
            };
            let staged = akort_daemon::state::StagedBinding {
                principal_id: "watcher-run".into(),
                environment_id: tx.env.to_owned(),
                target_key: akort_daemon::staging::target_key(&target),
            };
            tx.internal()
                .staged_bindings
                .insert("watch-batch".into(), staged);
            let body = b"full watcher output";
            tx.sql
                .execute(
                    "INSERT INTO staged_batches (batch_id, purpose, digest, body, sealed_cursor) VALUES ('watch-batch', ?1, ?2, ?3, 1)",
                    rusqlite::params![
                        purpose as i32,
                        akort_daemon::staging::digest(body),
                        body.as_slice()
                    ],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            let result = tx.make_ref(akort_daemon::staging::STAGED_BATCH_KIND, "watch-batch", 1);
            akort_daemon::mission::waves::enqueue_system_wake(
                tx,
                &lead,
                "watch:staged",
                "Watcher w-staged reports. Result: staged_batch watch-batch.".into(),
                Some(result),
            )?;
            // An earlier session's turn carried it, as `on_send_started` leaves it.
            let meta = tx.internal().agents.get_mut(&lead).expect("lead meta");
            let notice = meta.system_inbox.remove(0).transcript_id;
            let mut item = tx
                .get::<v1::TranscriptItem>(&notice)
                .cloned()
                .expect("notice");
            item.turn_id = "turn-earlier".into();
            tx.put(item);
            akort_daemon::mission::waves::enqueue_system_wake(
                tx,
                &lead,
                "stage_nudge:staged",
                "Required stage checks are still unmet.".into(),
                None,
            )
        })
        .await
        .expect("host")
        .expect("seed");

    let turn = rig.deliver().await;
    let replay = turn.replay.as_ref().expect("handoff replay");
    let notices: Vec<_> = replay
        .messages
        .iter()
        .filter(|message| message.text.contains("Watcher w-staged reports."))
        .collect();
    assert_eq!(notices.len(), 1, "the notice replays once");
    assert!(
        !notices[0].text.contains("full watcher output"),
        "an attachment never replays as the notice body"
    );
    assert_eq!(deliveries(&turn, "stage checks are still unmet"), 1);
    shutdown(rig.daemon);
}

#[tokio::test]
async fn a_delivered_notice_with_a_watcher_owned_staged_result_replays_as_text() {
    assert_delivered_staged_notice_replays_as_text(
        "hooks-replay-staged-watcher",
        v1::StagePurpose::MessageBody,
        Some("watcher-w-staged"),
    )
    .await;
}

#[tokio::test]
async fn a_delivered_notice_with_a_staged_result_of_another_purpose_replays_as_text() {
    assert_delivered_staged_notice_replays_as_text(
        "hooks-replay-staged-purpose",
        v1::StagePurpose::ReviewVerdict,
        None,
    )
    .await;
}
