use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use akort_daemon::Io;
use akort_daemon::harness::pool::{
    AcpConfig, AdapterRegistry, AntigravityAcp, HandoffReplay, LaunchSpec, PoolError,
    ReattachRefused, ReplayMessage, ReplayRole, RuntimeAdapter, RuntimeClass, SessionBinding,
    SessionKey, SessionLaunch, TerminateOutcome, ToolCallEvent, TurnAttempt, TurnObserver,
    TurnOutcome, TurnReconcile, TurnRequest, new_bind_token, terminate_verified,
};
use akort_daemon::mcp::advisories::{CommandSample, UsageSample};
use akort_daemon::process::{Liveness, ProcessHost, ProcfsHost};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::Notify;

const ACCOUNT: &str = "acct-acp";

#[test]
fn registered_in_production() {
    let registry = AdapterRegistry::production(Arc::new(ProcfsHost));
    let adapter = registry
        .get("antigravity")
        .expect("antigravity adapter registered");
    assert_eq!(adapter.adapter_key(), "antigravity");
    assert_eq!(adapter.runtime_class(), RuntimeClass::Multiplexed);
    assert!(adapter.reconnectable());
}

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Text(String, String),
    Tool(String, ToolCallEvent),
    Settled(String, TurnOutcome),
}

#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<(String, Seen)>>,
    changed: Notify,
}

impl Recorder {
    fn push(&self, agent_id: &str, seen: Seen) {
        self.seen.lock().push((agent_id.to_owned(), seen));
        self.changed.notify_waiters();
    }

    fn of(&self, agent_id: &str) -> Vec<Seen> {
        self.seen
            .lock()
            .iter()
            .filter(|(agent, _)| agent == agent_id)
            .map(|(_, seen)| seen.clone())
            .collect()
    }

    async fn until(&self, what: &str, done: impl Fn(&[(String, Seen)]) -> bool) {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let changed = self.changed.notified();
                if done(&self.seen.lock()) {
                    return;
                }
                changed.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}: {:?}", self.seen.lock()));
    }

    async fn settled(&self, agent_id: &str, intent_key: &str) -> TurnOutcome {
        let wanted = |seen: &(String, Seen)| match &seen.1 {
            Seen::Settled(key, outcome) if seen.0 == agent_id && key == intent_key => {
                Some(outcome.clone())
            }
            _ => None,
        };
        self.until(intent_key, |seen| seen.iter().any(|s| wanted(s).is_some()))
            .await;
        self.seen.lock().iter().find_map(wanted).unwrap()
    }
}

impl TurnObserver for Recorder {
    fn on_usage<'a>(&'a self, _agent_id: &'a str, _sample: UsageSample) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_file_edit<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_command<'a>(&'a self, _: &'a str, _: CommandSample) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_text<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        delta: &'a str,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            self.push(
                agent_id,
                Seen::Text(attempt.intent_key.clone(), delta.to_owned()),
            )
        })
    }

    fn on_tool_call<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        call: ToolCallEvent,
    ) -> Io<'a, ()> {
        Box::pin(async move { self.push(agent_id, Seen::Tool(attempt.intent_key.clone(), call)) })
    }

    fn on_turn_settled<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        outcome: TurnOutcome,
    ) -> Io<'a, ()> {
        Box::pin(
            async move { self.push(agent_id, Seen::Settled(attempt.intent_key.clone(), outcome)) },
        )
    }
}

/// A scratch state dir; on drop, SIGTERMs every identity-verified host its tests left running.
struct World {
    root: PathBuf,
    recorder: Arc<Recorder>,
}

impl World {
    fn new(label: &str) -> Self {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let root = PathBuf::from(format!("/tmp/akacp-{label}-{}", &id[id.len() - 10..]));
        std::fs::create_dir_all(root.join("store")).unwrap();
        Self {
            root,
            recorder: Arc::default(),
        }
    }

    fn config(&self, flags: &[&str]) -> AcpConfig {
        let mock = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/provider_adapters_e2e/fixtures/acp/mock-acp.py");
        let mut args = vec![mock.display().to_string()];
        args.extend(flags.iter().map(|flag| (*flag).to_owned()));
        AcpConfig {
            adapter_key: "antigravity",
            binary: PathBuf::from("python3"),
            args,
            env: [
                ("MOCK_ACP_LOG", self.root.join("mock.log")),
                ("MOCK_ACP_STORE", self.root.join("store")),
            ]
            .into_iter()
            .map(|(name, path)| (name.to_owned(), path.display().to_string()))
            .collect(),
            state_dir: Some(self.root.join("state")),
            request_timeout: Duration::from_secs(20),
            term_grace: Duration::from_secs(5),
        }
    }

    fn adapter(&self, flags: &[&str]) -> AntigravityAcp {
        AntigravityAcp::new(Arc::new(ProcfsHost), self.config(flags))
            .with_observer(self.recorder.clone())
    }

    fn spec(&self) -> LaunchSpec {
        LaunchSpec {
            cwd: self.root.clone(),
            ..LaunchSpec::default()
        }
    }

    /// Every message the mock read, with the pid of the host process that read it.
    fn received(&self) -> Vec<(u64, Value)> {
        std::fs::read_to_string(self.root.join("mock.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|entry| Some((entry["pid"].as_u64()?, entry.get("recv")?.clone())))
            .collect()
    }

    fn received_method(&self, method: &str) -> Vec<(u64, Value)> {
        self.received()
            .into_iter()
            .filter(|(_, message)| message["method"] == method)
            .collect()
    }

    fn permission_answers(&self) -> Vec<Value> {
        std::fs::read_to_string(self.root.join("mock.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|entry| entry.get("permission_answer").cloned())
            .collect()
    }

    fn host_records(&self) -> Vec<Value> {
        fn walk(dir: &Path, out: &mut Vec<Value>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.file_name().is_some_and(|name| name == "host.json") {
                    out.push(serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap());
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root.join("state"), &mut out);
        out
    }
}

impl Drop for World {
    fn drop(&mut self) {
        for record in self.host_records() {
            let launch = SessionLaunch {
                pid: record["pid"].as_u64().map(|pid| pid as u32),
                start_identity: record["start_identity"].as_str().map(str::to_owned),
                external_session_id: "cleanup".into(),
                control_channel_uri: None,
                session_bind_token: String::new(),
                process_group_token: None,
            };
            let _ = terminate_verified(&ProcfsHost, &launch);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn key(agent_id: &str) -> SessionKey {
    SessionKey {
        agent_id: agent_id.into(),
        harness_key: "antigravity".into(),
        provider_key: "google".into(),
        account_key: ACCOUNT.into(),
    }
}

fn turn(intent_key: &str, text: &str) -> TurnRequest {
    TurnRequest {
        attempt: TurnAttempt {
            intent_key: intent_key.into(),
            turn_id: format!("turn-{intent_key}"),
            turn_generation: 1,
        },
        thread_id: "thread".into(),
        text: text.into(),
        replay: None,
    }
}

async fn launch(
    adapter: &AntigravityAcp,
    world: &World,
    agent_id: &str,
) -> (SessionBinding, SessionLaunch) {
    let key = key(agent_id);
    let prepared = adapter.prepare(&key, &world.spec()).await.unwrap();
    let binding = SessionBinding::fresh(prepared);
    let launch = adapter.spawn(&key, &world.spec(), &binding).await.unwrap();
    binding.check(RuntimeClass::Multiplexed, &launch).unwrap();
    (binding, launch)
}

/// A next-generation binding on what `prepare` readied for `agent_id`.
async fn rebind(adapter: &AntigravityAcp, world: &World, agent_id: &str) -> SessionBinding {
    let prepared = adapter
        .prepare(&key(agent_id), &world.spec())
        .await
        .unwrap();
    SessionBinding {
        session_gen: 2,
        resume_attempt_id: "resume-2".into(),
        ..SessionBinding::fresh(prepared)
    }
}

fn pids(messages: &[(u64, Value)]) -> BTreeSet<u64> {
    messages.iter().map(|(pid, _)| *pid).collect()
}

fn alive(pid: u64, start_identity: &str) -> bool {
    ProcfsHost.inspect(pid as u32, start_identity) == Liveness::Alive
}

#[tokio::test]
async fn negotiated_multiplexing_runs_two_sessions_on_one_host() {
    let world = World::new("mux");
    let adapter = world.adapter(&["--multiplex"]);
    let (_, a) = launch(&adapter, &world, "agent-a").await;
    let (_, b) = launch(&adapter, &world, "agent-b").await;
    assert_eq!(a.control_channel_uri, b.control_channel_uri);
    assert_ne!(a.external_session_id, b.external_session_id);
    assert_eq!(pids(&world.received_method("session/new")).len(), 1);
    assert_eq!(world.host_records().len(), 1);

    let (turn_a, turn_b) = (turn("ia", "hello a"), turn("ib", "hello b"));
    let (ack_a, ack_b) = tokio::join!(
        adapter.deliver_turn(&a, &turn_a),
        adapter.deliver_turn(&b, &turn_b),
    );
    let ack_a = ack_a.unwrap();
    ack_b.unwrap();
    assert_eq!(
        adapter.deliver_turn(&a, &turn("ia", "hello a")).await,
        Ok(ack_a.clone())
    );
    assert_eq!(
        world.recorder.settled("agent-a", "ia").await,
        TurnOutcome::Completed
    );
    assert_eq!(
        world.recorder.settled("agent-b", "ib").await,
        TurnOutcome::Completed
    );
    assert_eq!(world.received_method("session/prompt").len(), 2);
    assert_eq!(
        world.recorder.of("agent-a")[..2],
        [
            Seen::Tool(
                "ia".into(),
                ToolCallEvent {
                    id: "call-1".into(),
                    name: "read_file".into(),
                    arguments_json: r#"{"path":"a.rs"}"#.into(),
                }
            ),
            Seen::Text(
                "ia".into(),
                format!("echo[{}]:hello a", a.external_session_id)
            ),
        ]
    );
    assert!(world.recorder.of("agent-b").contains(&Seen::Text(
        "ib".into(),
        format!("echo[{}]:hello b", b.external_session_id)
    )));
    assert_eq!(
        adapter.reconcile_turn(&a, "ia").await,
        TurnReconcile::Accepted(ack_a)
    );
    assert_eq!(
        adapter.reconcile_turn(&a, "never").await,
        TurnReconcile::NotExecuted
    );

    assert_eq!(adapter.terminate(&a).await, Ok(TerminateOutcome::Signaled));
    let host = &world.host_records()[0];
    assert!(alive(
        host["pid"].as_u64().unwrap(),
        host["start_identity"].as_str().unwrap()
    ));
}

#[tokio::test]
async fn a_missing_binary_or_relative_cwd_is_a_permanent_refusal() {
    let world = World::new("refuse");
    let missing = AntigravityAcp::new(
        Arc::new(ProcfsHost),
        AcpConfig {
            binary: world.root.join("no-such-agent"),
            ..world.config(&[])
        },
    );
    let refused = missing.prepare(&key("agent-a"), &world.spec()).await;
    assert!(
        matches!(refused, Err(PoolError::LaunchRefused(_))),
        "{refused:?}"
    );
    assert!(world.host_records().is_empty());

    let adapter = world.adapter(&[]);
    let prepared = adapter
        .prepare(&key("agent-a"), &world.spec())
        .await
        .unwrap();
    let relative = LaunchSpec {
        cwd: PathBuf::from("relative"),
        ..LaunchSpec::default()
    };
    let refused = adapter
        .spawn(&key("agent-a"), &relative, &SessionBinding::fresh(prepared))
        .await;
    assert!(
        matches!(refused, Err(PoolError::LaunchRefused(_))),
        "{refused:?}"
    );
    assert!(world.received_method("session/new").is_empty());
}

#[tokio::test]
async fn non_multiplexing_agents_get_one_host_per_session() {
    let world = World::new("solo");
    let adapter = world.adapter(&[]);
    let (_, a) = launch(&adapter, &world, "agent-a").await;
    let (_, b) = launch(&adapter, &world, "agent-b").await;
    assert_ne!(a.control_channel_uri, b.control_channel_uri);
    assert_eq!(pids(&world.received_method("session/new")).len(), 2);
    assert_eq!(world.host_records().len(), 2);

    assert_eq!(adapter.terminate(&a).await, Ok(TerminateOutcome::Signaled));
    assert_eq!(world.host_records().len(), 1);
    assert!(adapter.deliver_turn(&a, &turn("late", "x")).await.is_err());
}

#[tokio::test]
async fn a_terminated_session_rejects_turns_but_a_dead_host_stays_transient() {
    let world = World::new("mux");
    let adapter = world.adapter(&["--multiplex"]);
    let (_, a) = launch(&adapter, &world, "agent-a").await;
    let (_, b) = launch(&adapter, &world, "agent-b").await;
    adapter.terminate(&a).await.unwrap();
    assert!(matches!(
        adapter.deliver_turn(&a, &turn("late", "x")).await,
        Err(PoolError::TurnRejected(_))
    ));

    adapter
        .deliver_turn(&b, &turn("slow", "SLOW please"))
        .await
        .unwrap();
    world
        .recorder
        .until("slow turn to start", |seen| {
            seen.iter()
                .any(|(_, s)| *s == Seen::Text("slow".into(), "working".into()))
        })
        .await;
    let record = &world.host_records()[0];
    let host = SessionLaunch {
        pid: record["pid"].as_u64().map(|pid| pid as u32),
        start_identity: record["start_identity"].as_str().map(str::to_owned),
        external_session_id: "kill".into(),
        control_channel_uri: None,
        session_bind_token: String::new(),
        process_group_token: None,
    };
    terminate_verified(&ProcfsHost, &host).unwrap();
    assert!(matches!(
        world.recorder.settled("agent-b", "slow").await,
        TurnOutcome::Failed(_)
    ));
    assert!(matches!(
        adapter.deliver_turn(&b, &turn("after", "y")).await,
        Err(PoolError::Launch(_))
    ));
    assert!(matches!(
        adapter.cancel_turn(&b, &turn("after", "").attempt).await,
        Err(PoolError::Launch(_))
    ));
}

#[tokio::test]
async fn load_session_resumes_natively_on_a_fresh_host() {
    let world = World::new("load");
    let adapter = world.adapter(&["--load-session"]);
    let (_, first) = launch(&adapter, &world, "agent-a").await;
    assert_eq!(
        adapter.terminate(&first).await,
        Ok(TerminateOutcome::Signaled)
    );
    assert!(world.host_records().is_empty());

    let binding = rebind(&adapter, &world, "agent-a").await;
    assert_ne!(binding.control_channel_uri, first.control_channel_uri);
    let resumed = adapter
        .resume(
            &key("agent-a"),
            &world.spec(),
            &first.external_session_id,
            &binding,
        )
        .await
        .unwrap();
    binding.check(RuntimeClass::Multiplexed, &resumed).unwrap();
    assert_eq!(resumed.external_session_id, first.external_session_id);
    let loads = world.received_method("session/load");
    assert_eq!(loads.len(), 1);
    assert_eq!(
        loads[0].1["params"]["sessionId"],
        first.external_session_id.as_str()
    );

    adapter
        .deliver_turn(&resumed, &turn("after-load", "again"))
        .await
        .unwrap();
    assert_eq!(
        world.recorder.settled("agent-a", "after-load").await,
        TurnOutcome::Completed
    );
    assert!(
        !world
            .recorder
            .of("agent-a")
            .iter()
            .any(|seen| matches!(seen, Seen::Text(_, text) if text.contains("history"))),
        "history streamed during session/load must not reach the turn observer"
    );
}

#[tokio::test]
async fn without_load_session_resume_refuses_and_the_next_turn_carries_the_replay() {
    let world = World::new("replay");
    let adapter = world.adapter(&[]);
    let (_, first) = launch(&adapter, &world, "agent-a").await;
    adapter.terminate(&first).await.unwrap();

    let binding = rebind(&adapter, &world, "agent-a").await;
    let refused = adapter
        .resume(
            &key("agent-a"),
            &world.spec(),
            &first.external_session_id,
            &binding,
        )
        .await;
    assert!(
        matches!(refused, Err(PoolError::ResumeUnsupported(_))),
        "{refused:?}"
    );
    assert!(world.received_method("session/load").is_empty());

    let fresh = adapter
        .spawn(&key("agent-a"), &world.spec(), &binding)
        .await
        .unwrap();
    assert_ne!(fresh.external_session_id, first.external_session_id);
    let replay = HandoffReplay {
        packet_id: "hibernation:agent-a:1".into(),
        covered_from: 1,
        covered_to: 2,
        summary: None,
        messages: vec![ReplayMessage {
            ordinal: 1,
            role: ReplayRole::Owner,
            text: "REPLAYED-CONTEXT-42".into(),
        }],
    };
    let first_turn = TurnRequest {
        replay: Some(replay),
        ..turn("wake", "continue")
    };
    adapter.deliver_turn(&fresh, &first_turn).await.unwrap();
    assert_eq!(
        world.recorder.settled("agent-a", "wake").await,
        TurnOutcome::Completed
    );
    let prompts = world.received_method("session/prompt");
    let blocks = prompts[0].1["params"]["prompt"].as_array().unwrap().clone();
    assert_eq!(blocks.len(), 2);
    let replayed = blocks[0]["text"].as_str().unwrap();
    assert!(replayed.contains("<akort-handoff") && replayed.contains("REPLAYED-CONTEXT-42"));
    assert_eq!(blocks[1]["text"], "continue");
}

#[tokio::test]
async fn cancel_stops_the_running_turn_and_drops_a_queued_one() {
    let world = World::new("cancel");
    let adapter = world.adapter(&[]);
    let (_, session) = launch(&adapter, &world, "agent-a").await;
    adapter
        .deliver_turn(&session, &turn("slow", "SLOW please"))
        .await
        .unwrap();
    adapter
        .deliver_turn(&session, &turn("queued", "never runs"))
        .await
        .unwrap();
    world
        .recorder
        .until("slow turn to start", |seen| {
            seen.iter()
                .any(|(_, s)| *s == Seen::Text("slow".into(), "working".into()))
        })
        .await;
    adapter
        .cancel_turn(&session, &turn("queued", "").attempt)
        .await
        .unwrap();
    adapter
        .cancel_turn(&session, &turn("slow", "").attempt)
        .await
        .unwrap();
    assert_eq!(
        world.recorder.settled("agent-a", "slow").await,
        TurnOutcome::Cancelled
    );
    assert_eq!(
        world.recorder.settled("agent-a", "queued").await,
        TurnOutcome::Cancelled
    );
    assert_eq!(world.received_method("session/cancel").len(), 1);
    assert_eq!(world.received_method("session/prompt").len(), 1);
}

#[tokio::test]
async fn permission_requests_are_answered_with_a_reject_option() {
    let world = World::new("perm");
    let adapter = world.adapter(&[]);
    let (_, session) = launch(&adapter, &world, "agent-a").await;
    adapter
        .deliver_turn(&session, &turn("perm", "PERMISSION needed"))
        .await
        .unwrap();
    assert_eq!(
        world.recorder.settled("agent-a", "perm").await,
        TurnOutcome::Completed
    );
    assert_eq!(
        world.permission_answers(),
        vec![serde_json::json!({ "outcome": { "outcome": "selected", "optionId": "no" } })]
    );
}

#[tokio::test]
async fn a_fresh_supervisor_reattaches_the_live_host_and_refuses_mismatches() {
    let world = World::new("reattach");
    let first = world.adapter(&["--multiplex"]);
    let (binding, launched) = launch(&first, &world, "agent-a").await;
    drop(first);

    let fresh = world.adapter(&["--multiplex"]);
    let mismatched = [
        SessionBinding {
            session_bind_token: new_bind_token(),
            ..binding.clone()
        },
        SessionBinding {
            session_gen: binding.session_gen + 1,
            ..binding.clone()
        },
        SessionBinding {
            resume_attempt_id: "other".into(),
            ..binding.clone()
        },
    ];
    for wrong in &mismatched {
        assert_eq!(
            fresh.reattach(&key("agent-a"), wrong).await,
            Err(ReattachRefused::Mismatch),
            "{wrong:?}"
        );
    }
    let foreign = SessionKey {
        account_key: "acct-other".into(),
        ..key("agent-a")
    };
    assert_eq!(
        fresh.reattach(&foreign, &binding).await,
        Err(ReattachRefused::Mismatch)
    );
    assert_eq!(
        fresh
            .reattach(
                &key("agent-a"),
                &SessionBinding {
                    control_channel_uri: None,
                    ..binding.clone()
                }
            )
            .await,
        Err(ReattachRefused::NotReconnectable)
    );

    let reattached = fresh.reattach(&key("agent-a"), &binding).await.unwrap();
    assert_eq!(reattached.launch, launched);
    assert_eq!(reattached.session_gen, binding.session_gen);
    assert_eq!(world.received_method("initialize").len(), 1);
    fresh
        .deliver_turn(&reattached.launch, &turn("post-restart", "still there?"))
        .await
        .unwrap();
    assert_eq!(
        world.recorder.settled("agent-a", "post-restart").await,
        TurnOutcome::Completed
    );
}
