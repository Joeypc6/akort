//! Daemon crashes injected at each real `resuming` boundary, then a reopen (docs/architecture/07).

mod common;

use std::sync::Arc;

use akort_daemon::clock::ManualClock;
use akort_daemon::harness::hibernation::{Hibernator, Reconciled, ResumeStep, WakeOutcome};
use akort_daemon::harness::memory::FakeSampler;
use akort_daemon::harness::pool::{
    FakeAdapter, FakeCall, LaunchSpec, PoolError, ReattachRefused, Reattached, RuntimeAdapter,
    RuntimeClass, SessionKey, SessionLaunch, TerminateOutcome,
};
use akort_daemon::harness::session_store::{
    self as store, Admission, HandleState, HoldReason, LaunchMarker, SessionHandle,
};
use akort_daemon::process::ProcfsHost;
use akort_daemon::{AkortDaemon, DaemonConfig, Io, v1};
use common::TestDir;

/// Where the injected crash lands in a real `hibernated → resuming → warm` wake.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Boundary {
    /// After the `pre_spawn` reservation commits, before `spawning`.
    PreSpawn,
    /// Inside adapter dispatch, after `spawning` commits.
    Spawning,
    /// After the launch identity is persisted, before `warm` commits.
    Launched,
}

/// Crash-injecting adapter: panics mid-dispatch, or resumes into a scripted launch.
struct Crashing {
    inner: Arc<FakeAdapter>,
    panic_on_launch: bool,
    resume_with: Option<SessionLaunch>,
}

impl RuntimeAdapter for Crashing {
    fn adapter_key(&self) -> &'static str {
        self.inner.adapter_key()
    }

    fn runtime_class(&self) -> RuntimeClass {
        self.inner.runtime_class()
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        self.inner.spawn(key, spec)
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        external_session_id: &'a str,
        resume_attempt_id: &'a str,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            assert!(!self.panic_on_launch, "injected crash during dispatch");
            match &self.resume_with {
                Some(launch) => Ok(launch.clone()),
                None => {
                    self.inner
                        .resume(key, external_session_id, resume_attempt_id)
                        .await
                }
            }
        })
    }

    fn reattach<'a>(
        &'a self,
        uri: &'a str,
        attempt: &'a str,
        bind: &'a str,
        session_gen: i64,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        self.inner.reattach(uri, attempt, bind, session_gen)
    }

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        self.inner.terminate(launch)
    }
}

struct Env {
    dir: TestDir,
    clock: Arc<ManualClock>,
}

impl Env {
    fn new(label: &str) -> Self {
        Self {
            dir: TestDir::new(label),
            clock: common::clock(),
        }
    }

    fn open(&self) -> Arc<AkortDaemon> {
        AkortDaemon::open(DaemonConfig::new(self.dir.path()).with_clock(self.clock.clone()))
            .expect("open daemon")
    }

    fn hibernator(
        &self,
        daemon: &Arc<AkortDaemon>,
        adapter: Arc<dyn RuntimeAdapter>,
    ) -> Hibernator {
        Hibernator::new(
            daemon.clone(),
            Arc::new(FakeSampler::new(10.0)),
            self.clock.clone(),
            Arc::new(ProcfsHost),
        )
        .with_adapter(adapter.adapter_key(), adapter)
    }

    /// Hibernates a live session, parks a wake, crashes a real wake at `boundary`, then reopens the daemon.
    async fn crash_at(
        &self,
        session: &SessionKey,
        first: Arc<FakeAdapter>,
        boundary: Boundary,
        resume_with: Option<SessionLaunch>,
    ) -> Arc<AkortDaemon> {
        let daemon = self.open();
        let (agent_id, pinned) = (session.agent_id.clone(), session.clone());
        store::write(&daemon, move |tx| {
            let agent = v1::Agent {
                r#ref: Some(tx.make_ref("agents", &agent_id, 1)),
                state: Some(v1::AgentState::Waiting as i32),
                ..Default::default()
            };
            tx.put(agent);
            store::put_live_pin(tx, &pinned);
            Ok(())
        })
        .await
        .expect("seed agent");
        let launch = first
            .spawn(session, &LaunchSpec::default())
            .await
            .expect("first launch");
        let key = session.clone();
        store::write(&daemon, move |tx| store::create_warm(tx, &key, &launch, 0))
            .await
            .expect("warm");
        self.hibernator(&daemon, first.clone())
            .hibernate(session)
            .await
            .expect("hibernate");

        let crashing = Arc::new(Crashing {
            inner: first,
            panic_on_launch: boundary == Boundary::Spawning,
            resume_with,
        });
        let crash_step = match boundary {
            Boundary::PreSpawn => Some(ResumeStep::Reserved),
            Boundary::Spawning => None,
            Boundary::Launched => Some(ResumeStep::LaunchRecorded),
        };
        let hibernator = Arc::new(
            self.hibernator(&daemon, crashing)
                .with_resume_hook(Arc::new(move |step| {
                    assert_ne!(Some(step), crash_step, "injected crash at {step:?}")
                })),
        );
        let target = session.clone();
        let crashed = tokio::spawn(async move { hibernator.wake(&target).await }).await;
        assert!(
            crashed.as_ref().is_err_and(|error| error.is_panic()),
            "the wake must crash at {boundary:?}: {crashed:?}"
        );
        common::shutdown(daemon);
        self.open()
    }
}

fn key(agent: &str, harness: &str) -> SessionKey {
    SessionKey {
        agent_id: agent.into(),
        harness_key: harness.into(),
        provider_key: "anthropic".into(),
        account_key: "acct".into(),
    }
}

async fn get(daemon: &AkortDaemon, key: &SessionKey) -> SessionHandle {
    let key = key.clone();
    daemon
        .query_ledger(move |sql| Ok(store::load(sql, &key)))
        .await
        .expect("read")
        .expect("load")
        .expect("handle exists")
}

async fn admission(daemon: &AkortDaemon, agent: &str) -> Admission {
    let agent = agent.to_owned();
    store::write(daemon, move |tx| Ok(store::admission(tx, &agent)))
        .await
        .expect("admission")
}

fn launches(adapter: &FakeAdapter) -> usize {
    adapter
        .calls()
        .iter()
        .filter(|call| matches!(call, FakeCall::Spawn(_) | FakeCall::Resume { .. }))
        .count()
}

fn codex() -> Arc<FakeAdapter> {
    Arc::new(FakeAdapter::new("codex", RuntimeClass::Multiplexed))
}

fn claude() -> Arc<FakeAdapter> {
    Arc::new(FakeAdapter::new(
        "claude",
        RuntimeClass::PerSessionSubprocess,
    ))
}

/// Case 1 harness: a reconnectable host crashed after its launch identity was persisted.
async fn reboot_with_control_channel(
    label: &str,
    script: impl FnOnce(&SessionLaunch, i64) -> Result<Reattached, ReattachRefused>,
) -> (Vec<(SessionKey, Reconciled)>, SessionHandle, SessionLaunch) {
    let env = Env::new(label);
    let session = key("a1", "codex");
    let daemon = env
        .crash_at(&session, codex(), Boundary::Launched, None)
        .await;
    let persisted = get(&daemon, &session).await;
    assert_eq!(
        (persisted.state, persisted.launch_marker),
        (HandleState::Resuming, LaunchMarker::Spawning)
    );
    let launch = store::launch_of(&persisted, None);
    assert!(launch.control_channel_uri.is_some() && !launch.session_bind_token.is_empty());
    let adapter = codex();
    adapter.script_reattach(script(&launch, persisted.session_gen));
    let outcomes = env
        .hibernator(&daemon, adapter.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(
        adapter.calls(),
        vec![FakeCall::Reattach {
            control_channel_uri: launch.control_channel_uri.clone().unwrap(),
            resume_attempt_id: persisted.resume_attempt_id.clone().expect("attempt id"),
            session_bind_token: launch.session_bind_token.clone(),
            expected_session_gen: persisted.session_gen,
        }]
    );
    assert_eq!(launches(&adapter), 0, "reattach never spawns");
    (outcomes, get(&daemon, &session).await, launch)
}

#[tokio::test]
async fn resuming_with_control_channel_adopts_into_warm_only_after_attempt_bound_reattach() {
    let (outcomes, handle, launch) =
        reboot_with_control_channel("resume-reattach", |launch, session_gen| {
            Ok(Reattached {
                launch: launch.clone(),
                session_gen,
            })
        })
        .await;
    assert_eq!(outcomes, vec![(key("a1", "codex"), Reconciled::Reattached)]);
    assert_eq!(
        (handle.state, handle.launch_marker, handle.session_gen),
        (HandleState::Warm, LaunchMarker::Running, 2)
    );
    assert_eq!(handle.external_session_id, Some(launch.external_session_id));
}

#[tokio::test]
async fn resuming_reattach_refused_or_for_another_generation_is_never_adopted() {
    let (outcomes, handle, _) =
        reboot_with_control_channel("resume-refused", |_, _| Err(ReattachRefused::Mismatch)).await;
    assert_eq!(
        outcomes,
        vec![(key("a1", "codex"), Reconciled::RecoveryHold)]
    );
    assert_eq!(handle.state, HandleState::RecoveryHold);

    let (outcomes, handle, _) =
        reboot_with_control_channel("resume-stale-gen", |launch, session_gen| {
            Ok(Reattached {
                launch: launch.clone(),
                session_gen: session_gen + 1,
            })
        })
        .await;
    assert_eq!(
        outcomes,
        vec![(key("a1", "codex"), Reconciled::RecoveryHold)]
    );
    assert_eq!(handle.state, HandleState::RecoveryHold);
}

#[tokio::test]
async fn resuming_pre_spawn_with_no_live_process_reverts_to_hibernated_and_retries_once() {
    let env = Env::new("resume-prespawn");
    let session = key("a1", "claude");
    let daemon = env
        .crash_at(&session, claude(), Boundary::PreSpawn, None)
        .await;
    let crashed = get(&daemon, &session).await;
    assert_eq!(
        (crashed.state, crashed.launch_marker),
        (HandleState::Resuming, LaunchMarker::PreSpawn)
    );
    assert!(!crashed.is_retry_attempt());
    let process_id = store::session_process_id(&session);
    assert!(daemon.read(|s| s.get::<v1::OwnedProcess>(&process_id).is_none()));

    let adapter = claude();
    let hibernator = env.hibernator(&daemon, adapter.clone());
    let outcomes = hibernator.reconcile_on_boot().await.unwrap();
    assert!(
        matches!(
            &outcomes[..],
            [(k, Reconciled::Retried(WakeOutcome::Resumed { session_gen, .. }))]
                if *k == session && *session_gen == crashed.session_gen + 1
        ),
        "{outcomes:?}"
    );
    let handle = get(&daemon, &session).await;
    assert_eq!(
        (handle.state, handle.launch_marker),
        (HandleState::Warm, LaunchMarker::Running)
    );
    assert!(
        handle.is_retry_attempt(),
        "second attempt is the single retry"
    );
    assert_eq!(
        launches(&adapter),
        1,
        "exactly one launch: {:?}",
        adapter.calls()
    );
    assert_eq!(adapter.live_sessions(&session), 1);
    assert_eq!(admission(&daemon, "a1").await, Admission::Admit);
    assert!(hibernator.reconcile_on_boot().await.unwrap().is_empty());
}

#[tokio::test]
async fn resuming_pre_spawn_retry_that_fails_holds_instead_of_looping() {
    let env = Env::new("resume-prespawn-fail");
    let session = key("a1", "claude");
    let daemon = env
        .crash_at(&session, claude(), Boundary::PreSpawn, None)
        .await;
    let adapter = claude();
    adapter.fail_next_launch(PoolError::Launch("boom".into()));
    let hibernator = env.hibernator(&daemon, adapter.clone());

    let outcomes = hibernator.reconcile_on_boot().await.unwrap();
    assert_eq!(outcomes, vec![(session.clone(), Reconciled::RecoveryHold)]);
    assert_eq!(
        get(&daemon, &session).await.state,
        HandleState::RecoveryHold
    );
    assert_eq!(adapter.live_sessions(&session), 0);
    assert_eq!(launches(&adapter), 1, "one retry, no more");
    assert_eq!(
        hibernator.reconcile_on_boot().await.unwrap(),
        vec![(session.clone(), Reconciled::RecoveryHold)],
        "an ambiguous launch leaves no exit evidence, so the hold stays"
    );
    assert_eq!(launches(&adapter), 1);
}

#[tokio::test]
async fn resuming_spawning_is_ambiguous_and_enters_recovery_hold_without_spawning() {
    let env = Env::new("resume-spawning");
    let session = key("a1", "claude");
    let daemon = env
        .crash_at(&session, claude(), Boundary::Spawning, None)
        .await;
    let crashed = get(&daemon, &session).await;
    assert_eq!(
        (crashed.state, crashed.launch_marker),
        (HandleState::Resuming, LaunchMarker::Spawning)
    );

    let adapter = claude();
    let hibernator = env.hibernator(&daemon, adapter.clone());
    let outcomes = hibernator.reconcile_on_boot().await.unwrap();
    assert_eq!(outcomes, vec![(session.clone(), Reconciled::RecoveryHold)]);
    assert!(adapter.calls().is_empty(), "{:?}", adapter.calls());
    assert_eq!(
        get(&daemon, &session).await.state,
        HandleState::RecoveryHold
    );
    assert_eq!(
        admission(&daemon, "a1").await,
        Admission::Hold {
            reason: HoldReason::RecoveryHold
        }
    );
    assert_eq!(
        hibernator.wake(&session).await,
        Ok(WakeOutcome::NotWakeable(HandleState::RecoveryHold))
    );
    assert!(adapter.calls().is_empty());
}

#[cfg(target_os = "linux")]
mod orphan {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, Command};

    use akort_daemon::harness::pool::process_group_token;
    use akort_daemon::process::{Liveness, ProcessHost};

    use super::*;

    struct Orphan(Child);

    impl Drop for Orphan {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Crashes a wake after it persisted a real live process, reboots, and checks the fence-then-hold.
    async fn reboot_with_live_orphan(
        label: &str,
        harness: &str,
        first: Arc<FakeAdapter>,
        adapter: Arc<FakeAdapter>,
        control_channel_uri: Option<&str>,
    ) -> (Env, Arc<AkortDaemon>, SessionKey) {
        let child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        let mut orphan = Orphan(child);
        let start_identity = ProcfsHost::start_identity(pid).expect("start identity");
        let launch = SessionLaunch {
            pid: Some(pid),
            start_identity: Some(start_identity.clone()),
            external_session_id: "fake-session-1".into(),
            control_channel_uri: control_channel_uri.map(str::to_owned),
            session_bind_token: "bind-orphan".into(),
            process_group_token: Some(process_group_token(pid)),
        };
        let env = Env::new(label);
        let session = key("a1", harness);
        let daemon = env
            .crash_at(&session, first, Boundary::Launched, Some(launch))
            .await;
        let process_id = store::session_process_id(&session);
        let recorded = daemon
            .read(|s| s.get::<v1::OwnedProcess>(&process_id).cloned())
            .expect("orphan recorded with its start identity");
        assert_eq!(recorded.start_identity, start_identity);
        assert_eq!(ProcfsHost.inspect(pid, &start_identity), Liveness::Alive);

        let hibernator = env.hibernator(&daemon, adapter.clone());
        let outcomes = hibernator.reconcile_on_boot().await.unwrap();
        assert_eq!(outcomes, vec![(session.clone(), Reconciled::RecoveryHold)]);
        assert_eq!(
            orphan.0.wait().unwrap().signal(),
            Some(15),
            "SIGTERM via start_identity"
        );
        assert_eq!(ProcfsHost.inspect(pid, &start_identity), Liveness::Exited);
        assert_eq!(
            get(&daemon, &session).await.state,
            HandleState::RecoveryHold
        );
        assert!(
            daemon.read(|s| s.get::<v1::OwnedProcess>(&process_id).is_some()),
            "identity is kept until a later reconcile proves exit"
        );
        assert_eq!(launches(&adapter), 0, "no duplicate native session");
        assert_eq!(adapter.live_sessions(&session), 0);
        assert_eq!(
            hibernator.wake(&session).await,
            Ok(WakeOutcome::NotWakeable(HandleState::RecoveryHold))
        );
        (env, daemon, session)
    }

    #[tokio::test]
    async fn alive_orphan_without_control_channel_is_terminated_and_held_never_warm() {
        let (env, daemon, session) =
            reboot_with_live_orphan("resume-orphan", "claude", claude(), claude(), None).await;
        common::shutdown(daemon);
        let daemon = env.open();
        let adapter = claude();
        let outcomes = env
            .hibernator(&daemon, adapter.clone())
            .reconcile_on_boot()
            .await
            .unwrap();
        assert_eq!(
            outcomes,
            vec![(session.clone(), Reconciled::Released)],
            "the next boot proves exit and releases the hold"
        );
        assert_eq!(get(&daemon, &session).await.state, HandleState::Hibernated);
        let process_id = store::session_process_id(&session);
        assert!(daemon.read(|s| s.get::<v1::OwnedProcess>(&process_id).is_none()));
        assert_eq!(launches(&adapter), 0);
    }

    #[tokio::test]
    async fn alive_orphan_failing_reattach_handshake_is_terminated_and_held_never_warm() {
        let adapter = codex();
        adapter.script_reattach(Err(ReattachRefused::Mismatch));
        reboot_with_live_orphan(
            "resume-orphan-refused",
            "codex",
            codex(),
            adapter.clone(),
            Some("fake://codex/orphan"),
        )
        .await;
        assert!(
            adapter
                .calls()
                .iter()
                .any(|call| matches!(call, FakeCall::Reattach { session_bind_token, .. } if session_bind_token == "bind-orphan")),
            "handshake was attempted and refused"
        );
    }
}
