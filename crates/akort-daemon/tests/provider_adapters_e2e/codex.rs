use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use akort_daemon::harness::pool::{
    AdapterRegistry, CodexAppServer, CodexConfig, LaunchSpec, PoolError, Prepared, ReattachRefused,
    RuntimeAdapter, RuntimeClass, SessionBinding, SessionKey, SessionLaunch, TerminateOutcome,
    TurnAccepted, TurnAttempt, TurnObserver, TurnOutcome, TurnReconcile, TurnRequest,
    new_bind_token,
};
use akort_daemon::mcp::advisories::{CommandSample, UsageSample};
use akort_daemon::process::ProcfsHost;
use akort_daemon::{Io, v1};
use parking_lot::Mutex;
use tokio::sync::Notify;

const ACCOUNT: &str = "acct-codex";

#[test]
fn registered_in_production() {
    let registry = AdapterRegistry::production(Arc::new(ProcfsHost));
    let adapter = registry.get("codex").expect("codex adapter registered");
    assert_eq!(adapter.adapter_key(), "codex");
    assert_eq!(adapter.runtime_class(), RuntimeClass::Multiplexed);
    assert_eq!(adapter.low_memory(), v1::CapabilitySupport::Supported);
    assert!(adapter.reconnectable());
}

/// A scratch root whose mock hosts are killed on drop; detached hosts would otherwise outlive the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let path = PathBuf::from(format!("/tmp/akx-{label}-{}", &id[id.len() - 10..]));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn config(&self) -> CodexConfig {
        CodexConfig {
            // Executed in place: writing a fresh executable races parallel tests' forks into ETXTBSY.
            binary: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/provider_adapters_e2e/fixtures/codex/mock-app-server.py"),
            state_dir: self.0.join("h"),
            startup_timeout: Duration::from_secs(20),
            request_timeout: Duration::from_secs(10),
            ..CodexConfig::default()
        }
    }

    fn adapter(&self, recorder: &Arc<Recorder>) -> CodexAppServer {
        CodexAppServer::new(Arc::new(ProcfsHost), self.config()).with_observer(recorder.clone())
    }

    fn spec(&self) -> LaunchSpec {
        LaunchSpec {
            cwd: self.0.clone(),
            ..LaunchSpec::default()
        }
    }

    fn host_dirs(&self) -> Vec<PathBuf> {
        match std::fs::read_dir(self.0.join("h")) {
            Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
            Err(_) => Vec::new(),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for dir in self.host_dirs() {
            if let Some(pid) = mock_pid_in(&dir) {
                kill_mock(pid, &dir);
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn instance_dir(uri: &str) -> PathBuf {
    Path::new(uri.strip_prefix("unix://").unwrap())
        .parent()
        .unwrap()
        .to_path_buf()
}

fn mock_pid_in(dir: &Path) -> Option<u32> {
    std::fs::read_to_string(dir.join("mock.pid"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn mock_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        !stat
            .rsplit_once(')')
            .unwrap()
            .1
            .trim_start()
            .starts_with('Z')
    })
}

/// SIGKILLs a mock this test started, only after its argv proves it serves `dir`'s socket.
fn kill_mock(pid: u32, dir: &Path) {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let socket = dir.join("app.sock");
    if !String::from_utf8_lossy(&cmdline).contains(&*socket.to_string_lossy()) {
        return;
    }
    if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

fn turn_starts(uri: &str, intent_key: &str) -> usize {
    std::fs::read_to_string(instance_dir(uri).join("requests.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|request| {
            request["method"] == "turn/start"
                && request["params"]["clientUserMessageId"] == intent_key
        })
        .count()
}

fn key(agent_id: &str) -> SessionKey {
    SessionKey {
        agent_id: agent_id.into(),
        harness_key: "codex".into(),
        provider_key: "openai".into(),
        account_key: ACCOUNT.into(),
    }
}

fn attempt(name: &str) -> TurnAttempt {
    TurnAttempt {
        intent_key: format!("intent-{name}"),
        turn_id: format!("turn-{name}"),
        turn_generation: 1,
    }
}

fn turn(attempt: &TurnAttempt, text: &str) -> TurnRequest {
    TurnRequest {
        attempt: attempt.clone(),
        thread_id: "thread".into(),
        text: text.into(),
        replay: None,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Text(String, String),
    Tool(String, String),
    Command(String),
    FileEdit(String, u64),
    Usage(UsageSample),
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

    fn seen(&self) -> Vec<(String, Seen)> {
        self.seen.lock().clone()
    }

    async fn until(&self, done: impl Fn(&[(String, Seen)]) -> bool) {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let changed = self.changed.notified();
                if done(&self.seen.lock()) {
                    return;
                }
                changed.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("observer never saw the expected events: {:?}", self.seen()));
    }

    async fn settled(&self, turn_id: &str) -> TurnOutcome {
        self.until(|seen| {
            seen.iter()
                .any(|(_, s)| matches!(s, Seen::Settled(id, _) if id == turn_id))
        })
        .await;
        self.seen()
            .into_iter()
            .find_map(|(_, s)| match s {
                Seen::Settled(id, outcome) if id == turn_id => Some(outcome),
                _ => None,
            })
            .unwrap()
    }

    async fn first_text(&self, turn_id: &str) {
        self.until(|seen| {
            seen.iter()
                .any(|(_, s)| matches!(s, Seen::Text(id, _) if id == turn_id))
        })
        .await;
    }

    fn text_of(&self, turn_id: &str) -> String {
        self.seen()
            .into_iter()
            .filter_map(|(_, s)| match s {
                Seen::Text(id, delta) if id == turn_id => Some(delta),
                _ => None,
            })
            .collect()
    }

    fn settles_of(&self, turn_id: &str) -> usize {
        self.seen()
            .iter()
            .filter(|(_, s)| matches!(s, Seen::Settled(id, _) if id == turn_id))
            .count()
    }
}

impl TurnObserver for Recorder {
    fn on_usage<'a>(&'a self, agent_id: &'a str, sample: UsageSample) -> Io<'a, ()> {
        Box::pin(async move { self.push(agent_id, Seen::Usage(sample)) })
    }

    fn on_file_edit<'a>(
        &'a self,
        agent_id: &'a str,
        path: &'a str,
        changed_loc: u64,
    ) -> Io<'a, ()> {
        Box::pin(async move { self.push(agent_id, Seen::FileEdit(path.into(), changed_loc)) })
    }

    fn on_command<'a>(&'a self, agent_id: &'a str, sample: CommandSample) -> Io<'a, ()> {
        Box::pin(async move { self.push(agent_id, Seen::Command(sample.command)) })
    }

    fn on_text<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        delta: &'a str,
    ) -> Io<'a, ()> {
        Box::pin(
            async move { self.push(agent_id, Seen::Text(attempt.turn_id.clone(), delta.into())) },
        )
    }

    fn on_tool_call<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        call: akort_daemon::harness::pool::ToolCallEvent,
    ) -> Io<'a, ()> {
        Box::pin(async move { self.push(agent_id, Seen::Tool(attempt.turn_id.clone(), call.name)) })
    }

    fn on_turn_settled<'a>(
        &'a self,
        agent_id: &'a str,
        attempt: &'a TurnAttempt,
        outcome: TurnOutcome,
    ) -> Io<'a, ()> {
        Box::pin(
            async move { self.push(agent_id, Seen::Settled(attempt.turn_id.clone(), outcome)) },
        )
    }
}

async fn spawn_session(
    adapter: &CodexAppServer,
    scratch: &Scratch,
    key: &SessionKey,
    tweak: impl FnOnce(SessionBinding) -> SessionBinding,
) -> (SessionBinding, SessionLaunch) {
    let prepared = adapter.prepare(key, &scratch.spec()).await.unwrap();
    let binding = tweak(SessionBinding::fresh(prepared));
    let launch = adapter.spawn(key, &scratch.spec(), &binding).await.unwrap();
    binding.check(RuntimeClass::Multiplexed, &launch).unwrap();
    (binding, launch)
}

fn expected_echo(text: &str) -> String {
    text.split_whitespace()
        .enumerate()
        .map(|(i, word)| format!("{word}#{i} "))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sessions_multiplex_one_host_with_interleaved_streams() {
    let scratch = Scratch::new("cx-mux");
    let recorder = Arc::new(Recorder::default());
    let adapter = scratch.adapter(&recorder);
    let (a, b) = (key("agent-a"), key("agent-b"));
    let (binding_a, la) = spawn_session(&adapter, &scratch, &a, |b| b).await;
    let (_, lb) = spawn_session(&adapter, &scratch, &b, |b| b).await;
    assert_eq!(la.control_channel_uri, lb.control_channel_uri);
    assert_ne!(la.external_session_id, lb.external_session_id);
    assert_eq!(
        (
            la.pid,
            la.start_identity.as_ref(),
            la.process_group_token.as_ref()
        ),
        (None, None, None)
    );
    assert_eq!(
        scratch.host_dirs().len(),
        1,
        "one host process serves both sessions"
    );

    let text_a = "alpha beta gamma delta epsilon zeta eta theta tool";
    let text_b = "one two three four five six seven eight edit";
    let (ta, tb) = (attempt("a1"), attempt("b1"));
    let (turn_a, turn_b) = (turn(&ta, text_a), turn(&tb, text_b));
    let (acked_a, acked_b) = tokio::join!(
        adapter.deliver_turn(&la, &turn_a),
        adapter.deliver_turn(&lb, &turn_b),
    );
    let (acked_a, acked_b) = (acked_a.unwrap(), acked_b.unwrap());
    assert_ne!(acked_a.runtime_ack_id, acked_b.runtime_ack_id);
    assert_eq!(recorder.settled("turn-a1").await, TurnOutcome::Completed);
    assert_eq!(recorder.settled("turn-b1").await, TurnOutcome::Completed);

    assert_eq!(recorder.text_of("turn-a1"), expected_echo(text_a));
    assert_eq!(recorder.text_of("turn-b1"), expected_echo(text_b));
    let seen = recorder.seen();
    let text_agents: Vec<&str> = seen
        .iter()
        .filter(|(_, s)| matches!(s, Seen::Text(..)))
        .map(|(agent, _)| agent.as_str())
        .collect();
    for (agent, s) in &seen {
        if let Seen::Text(turn_id, _) = s {
            assert_eq!(
                agent,
                if turn_id == "turn-a1" {
                    "agent-a"
                } else {
                    "agent-b"
                }
            );
        }
    }
    let switches = text_agents.windows(2).filter(|w| w[0] != w[1]).count();
    assert!(switches >= 2, "streams did not interleave: {text_agents:?}");
    assert!(seen.contains(&(
        "agent-a".into(),
        Seen::Tool("turn-a1".into(), "shell".into())
    )));
    assert!(seen.contains(&("agent-a".into(), Seen::Command("echo hi".into()))));
    assert!(seen.contains(&("agent-b".into(), Seen::FileEdit("src/lib.rs".into(), 3))));
    for agent in ["agent-a", "agent-b"] {
        assert!(
            seen.iter().any(|(who, s)| who == agent
                && matches!(s, Seen::Usage(u) if u.context_tokens > 100 && u.cumulative_input_tokens >= u.context_tokens)),
            "no usage for {agent}: {seen:?}"
        );
    }
    let usage_a = seen
        .iter()
        .find_map(|(who, s)| match s {
            Seen::Usage(u) if who == "agent-a" => Some(u.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        usage_a.session,
        Some(a.sample_session(binding_a.session_gen))
    );
    let call = usage_a.call.expect("codex reports per-call tokens");
    assert_eq!(call.call_key, "intent-a1");
    assert_eq!(call.uncached_input_tokens, 100 + text_a.len() as u64);
    assert_eq!(call.output_tokens, text_a.split_whitespace().count() as u64);

    let retried = adapter.deliver_turn(&la, &turn(&ta, text_a)).await.unwrap();
    assert_eq!(retried, acked_a);
    let uri = la.control_channel_uri.as_deref().unwrap();
    assert_eq!(
        turn_starts(uri, "intent-a1"),
        1,
        "a retried intent was replayed"
    );
    assert_eq!(
        adapter.reconcile_turn(&la, "intent-a1").await,
        TurnReconcile::Accepted(acked_a)
    );
    assert_eq!(
        adapter.reconcile_turn(&la, "intent-never").await,
        TurnReconcile::NotExecuted
    );
    assert_eq!(recorder.settles_of("turn-a1"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_usage_snapshot_is_counted_once_across_turns() {
    let scratch = Scratch::new("cx-resend");
    let recorder = Arc::new(Recorder::default());
    let adapter = scratch.adapter(&recorder);
    let a = key("agent-a");
    let (_, launch) = spawn_session(&adapter, &scratch, &a, |b| b).await;
    let mut calls = Vec::new();
    for (name, text) in [("r1", "hello resend"), ("r2", "again")] {
        let attempt = attempt(name);
        adapter
            .deliver_turn(&launch, &turn(&attempt, text))
            .await
            .unwrap();
        let turn_id = format!("turn-{name}");
        assert_eq!(recorder.settled(&turn_id).await, TurnOutcome::Completed);
        let call = recorder
            .seen
            .lock()
            .iter()
            .filter_map(|(_, seen)| match seen {
                Seen::Usage(usage) => usage.call.clone(),
                _ => None,
            })
            .find(|call| call.call_key == attempt.intent_key)
            .expect("usage for the turn");
        calls.push((
            call.uncached_input_tokens,
            call.cached_read_tokens,
            call.output_tokens,
        ));
    }
    assert_eq!(
        calls,
        [(100 + 12, 0, 2), (100 + 5, 0, 1)],
        "the resent snapshot (same last, unchanged total) adds nothing, in its turn or the next"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_interrupts_the_running_turn() {
    let scratch = Scratch::new("cx-cancel");
    let recorder = Arc::new(Recorder::default());
    let adapter = scratch.adapter(&recorder);
    let a = key("agent-a");
    let (_, launch) = spawn_session(&adapter, &scratch, &a, |b| b).await;
    let slow = attempt("slow");
    adapter
        .deliver_turn(&launch, &turn(&slow, "slow stream"))
        .await
        .unwrap();
    recorder.first_text("turn-slow").await;
    adapter.cancel_turn(&launch, &slow).await.unwrap();
    assert_eq!(recorder.settled("turn-slow").await, TurnOutcome::Cancelled);
    let unknown = attempt("never-delivered");
    adapter.cancel_turn(&launch, &unknown).await.unwrap();

    let next = attempt("after");
    adapter
        .deliver_turn(&launch, &turn(&next, "still here"))
        .await
        .unwrap();
    assert_eq!(recorder.settled("turn-after").await, TurnOutcome::Completed);
    assert_eq!(recorder.settles_of("turn-slow"), 1);
    assert_eq!(
        adapter.cancel_turn(&launch, &next).await,
        Ok(()),
        "cancelling a settled turn is a benign race"
    );

    let rejected = attempt("rejected");
    let refused = adapter
        .deliver_turn(&launch, &turn(&rejected, "reject this"))
        .await;
    assert!(
        matches!(refused, Err(PoolError::TurnRejected(_))),
        "{refused:?}"
    );
    assert_eq!(
        adapter.reconcile_turn(&launch, "intent-rejected").await,
        TurnReconcile::NotExecuted
    );

    let pinned = attempt("pinned");
    adapter
        .deliver_turn(&launch, &turn(&pinned, "slow pinned"))
        .await
        .unwrap();
    recorder.first_text("turn-pinned").await;
    let refused = adapter.cancel_turn(&launch, &pinned).await;
    assert!(
        matches!(refused, Err(PoolError::TurnRejected(_))),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fresh_adapter_reattaches_to_the_still_running_host() {
    let scratch = Scratch::new("cx-reattach");
    let a = key("agent-a");
    let first_recorder = Arc::new(Recorder::default());
    let first = scratch.adapter(&first_recorder);
    let (binding, launch) = spawn_session(&first, &scratch, &a, |b| SessionBinding {
        resume_attempt_id: "resume-7".into(),
        session_gen: 4,
        ..b
    })
    .await;
    first
        .deliver_turn(&launch, &turn(&attempt("before"), "before restart"))
        .await
        .unwrap();
    assert_eq!(
        first_recorder.settled("turn-before").await,
        TurnOutcome::Completed
    );
    let uri = launch.control_channel_uri.clone().unwrap();
    let pid = mock_pid_in(&instance_dir(&uri)).unwrap();
    drop(first);
    assert!(mock_alive(pid), "the detached host must outlive the daemon");

    let refusals = [
        SessionBinding {
            session_bind_token: new_bind_token(),
            ..binding.clone()
        },
        SessionBinding {
            session_gen: 5,
            ..binding.clone()
        },
        SessionBinding {
            resume_attempt_id: "resume-other".into(),
            ..binding.clone()
        },
    ];
    let probe = scratch.adapter(&Arc::new(Recorder::default()));
    for wrong in &refusals {
        assert_eq!(
            probe.reattach(&a, wrong).await,
            Err(ReattachRefused::Mismatch),
            "{wrong:?}"
        );
    }
    let no_channel = SessionBinding {
        control_channel_uri: None,
        ..binding.clone()
    };
    assert_eq!(
        probe.reattach(&a, &no_channel).await,
        Err(ReattachRefused::NotReconnectable)
    );
    drop(probe);

    let recorder = Arc::new(Recorder::default());
    let fresh = scratch.adapter(&recorder);
    let reattached = fresh.reattach(&a, &binding).await.unwrap();
    assert_eq!(reattached.session_gen, 4);
    assert_eq!(reattached.launch, launch);
    binding
        .check(RuntimeClass::Multiplexed, &reattached.launch)
        .unwrap();
    for wrong in &refusals[1..] {
        assert_eq!(
            fresh.reattach(&a, wrong).await,
            Err(ReattachRefused::Mismatch),
            "{wrong:?}"
        );
    }
    assert_eq!(
        scratch.host_dirs().len(),
        1,
        "reattach must not start a second host"
    );
    assert_eq!(mock_pid_in(&instance_dir(&uri)), Some(pid));

    let after = attempt("after");
    fresh
        .deliver_turn(&reattached.launch, &turn(&after, "after restart"))
        .await
        .unwrap();
    assert_eq!(recorder.settled("turn-after").await, TurnOutcome::Completed);
    assert_eq!(
        recorder.text_of("turn-after"),
        expected_echo("after restart")
    );
    assert!(matches!(
        fresh
            .reconcile_turn(&reattached.launch, "intent-before")
            .await,
        TurnReconcile::Unknown(_)
    ));
    assert_eq!(
        fresh.prepare(&a, &scratch.spec()).await.unwrap(),
        Prepared {
            control_channel_uri: Some(uri)
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crashed_host_restarts_on_a_new_uri_and_refuses_the_old_binding() {
    let scratch = Scratch::new("cx-crash");
    let recorder = Arc::new(Recorder::default());
    let adapter = scratch.adapter(&recorder);
    let a = key("agent-a");
    let (binding, launch) = spawn_session(&adapter, &scratch, &a, |b| b).await;
    let old_uri = launch.control_channel_uri.clone().unwrap();
    adapter
        .deliver_turn(&launch, &turn(&attempt("doomed"), "slow doomed"))
        .await
        .unwrap();
    recorder.first_text("turn-doomed").await;
    let dir = instance_dir(&old_uri);
    kill_mock(mock_pid_in(&dir).unwrap(), &dir);
    assert!(matches!(
        recorder.settled("turn-doomed").await,
        TurnOutcome::Failed(_)
    ));
    let late = adapter
        .deliver_turn(&launch, &turn(&attempt("late"), "late"))
        .await;
    assert!(
        matches!(late, Err(PoolError::Launch(_))),
        "a dead host is transient: {late:?}"
    );

    let new_uri = adapter
        .prepare(&a, &scratch.spec())
        .await
        .unwrap()
        .control_channel_uri
        .unwrap();
    assert_ne!(new_uri, old_uri);
    assert_eq!(
        adapter.reattach(&a, &binding).await,
        Err(ReattachRefused::Mismatch)
    );
    let fresh = scratch.adapter(&Arc::new(Recorder::default()));
    assert_eq!(
        fresh.reattach(&a, &binding).await,
        Err(ReattachRefused::Mismatch)
    );
    let stale_spawn = adapter
        .spawn(
            &a,
            &scratch.spec(),
            &SessionBinding {
                session_bind_token: new_bind_token(),
                ..binding.clone()
            },
        )
        .await;
    assert!(
        stale_spawn.is_err(),
        "a binding prepared on the dead host must not spawn"
    );

    let (_, relaunched) = spawn_session(&adapter, &scratch, &a, |b| b).await;
    assert_eq!(
        relaunched.control_channel_uri.as_deref(),
        Some(new_uri.as_str())
    );
    adapter
        .deliver_turn(&relaunched, &turn(&attempt("reborn"), "reborn host"))
        .await
        .unwrap();
    assert_eq!(
        recorder.settled("turn-reborn").await,
        TurnOutcome::Completed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminate_unbinds_one_session_and_resume_reloads_its_thread() {
    let scratch = Scratch::new("cx-term");
    let recorder = Arc::new(Recorder::default());
    let adapter = scratch.adapter(&recorder);
    let (a, b) = (key("agent-a"), key("agent-b"));
    let (binding_a, la) = spawn_session(&adapter, &scratch, &a, |b| b).await;
    let (binding_b, lb) = spawn_session(&adapter, &scratch, &b, |b| b).await;
    let uri = la.control_channel_uri.clone().unwrap();
    let pid = mock_pid_in(&instance_dir(&uri)).unwrap();

    assert_eq!(
        adapter.terminate(&la).await,
        Ok(TerminateOutcome::NotRunning)
    );
    assert!(mock_alive(pid), "terminate must never stop the shared host");
    assert!(
        adapter
            .deliver_turn(&la, &turn(&attempt("gone"), "gone"))
            .await
            .is_err()
    );
    assert!(matches!(
        adapter.reconcile_turn(&la, "intent-gone").await,
        TurnReconcile::Unknown(_)
    ));
    adapter
        .deliver_turn(&lb, &turn(&attempt("b"), "b lives"))
        .await
        .unwrap();
    assert_eq!(recorder.settled("turn-b").await, TurnOutcome::Completed);

    let fresh = scratch.adapter(&Arc::new(Recorder::default()));
    assert_eq!(
        fresh.reattach(&a, &binding_a).await,
        Err(ReattachRefused::Mismatch)
    );
    assert!(fresh.reattach(&b, &binding_b).await.is_ok());
    drop(fresh);

    let prepared = adapter.prepare(&a, &scratch.spec()).await.unwrap();
    let resumed_binding = SessionBinding {
        session_gen: 2,
        ..SessionBinding::fresh(prepared)
    };
    let resumed = adapter
        .resume(
            &a,
            &scratch.spec(),
            &la.external_session_id,
            &resumed_binding,
        )
        .await
        .unwrap();
    resumed_binding
        .check(RuntimeClass::Multiplexed, &resumed)
        .unwrap();
    assert_eq!(resumed.external_session_id, la.external_session_id);
    let back = attempt("back");
    let accepted: TurnAccepted = adapter
        .deliver_turn(&resumed, &turn(&back, "back again"))
        .await
        .unwrap();
    assert_eq!(recorder.settled("turn-back").await, TurnOutcome::Completed);
    assert_eq!(
        adapter.reconcile_turn(&resumed, "intent-back").await,
        TurnReconcile::Accepted(accepted)
    );
    assert!(matches!(
        adapter.reconcile_turn(&resumed, "intent-other").await,
        TurnReconcile::Unknown(_)
    ));
    let prepared = adapter.prepare(&a, &scratch.spec()).await.unwrap();
    let lost = SessionBinding {
        session_gen: 3,
        ..SessionBinding::fresh(prepared)
    };
    let missing = adapter
        .resume(&a, &scratch.spec(), "no-such-thread", &lost)
        .await;
    assert!(
        matches!(missing, Err(PoolError::ResumeUnsupported(_))),
        "{missing:?}"
    );
    assert!(
        adapter.spawn(&a, &scratch.spec(), &lost).await.is_ok(),
        "handoff fallback spawns on the same binding"
    );
    assert_eq!(scratch.host_dirs().len(), 1);
}
