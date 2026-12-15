//! Daemon crashes injected at each real `resuming` boundary, then a reopen (docs/architecture/07).

mod common;

use std::sync::Arc;

use akort_daemon::clock::ManualClock;
use akort_daemon::harness::hibernation::{Hibernator, Reconciled, ResumeStep, WakeOutcome};
use akort_daemon::harness::memory::FakeSampler;
use akort_daemon::harness::pool::{
    FakeAdapter, FakeCall, LaunchSpec, PoolError, Prepared, ReattachRefused, Reattached,
    RuntimeAdapter, RuntimeClass, SessionBinding, SessionKey, SessionLaunch, TerminateOutcome,
};
use akort_daemon::harness::session_store::{
    self as store, Admission, HandleState, HoldReason, LaunchMarker, SessionHandle,
};
use akort_daemon::harness::workspace::{LaunchSpecSource, WorkspaceError};
use akort_daemon::process::ProcfsHost;
use akort_daemon::state::DaemonState;
use akort_daemon::{AkortDaemon, DaemonConfig, Io, v1};
use common::TestDir;

/// Where the injected crash lands in a real `hibernated → resuming → warm` wake.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Boundary {
    /// After the `pre_spawn` reservation commits, before `spawning`.
    PreSpawn,
    /// Inside adapter dispatch, after `spawning` commits.
    Spawning,
    /// After the provider accepted the session RPC, before its launch is recorded.
    Accepted,
    /// After the launch identity is persisted, before `warm` commits.
    Launched,
}

/// Crash-injecting adapter: panics before or after the provider accepts, or resumes into a scripted launch echoing the binding.
struct Crashing {
    inner: Arc<FakeAdapter>,
    boundary: Boundary,
    resume_with: Option<SessionLaunch>,
}

impl RuntimeAdapter for Crashing {
    fn adapter_key(&self) -> &'static str {
        self.inner.adapter_key()
    }

    fn runtime_class(&self) -> RuntimeClass {
        self.inner.runtime_class()
    }

    fn prepare<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<Prepared, PoolError>> {
        self.inner.prepare(key, spec)
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        self.inner.spawn(key, spec, binding)
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        external_session_id: &'a str,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            assert_ne!(
                self.boundary,
                Boundary::Spawning,
                "injected crash during dispatch"
            );
            let launched = match &self.resume_with {
                Some(launch) => Ok(SessionLaunch {
                    session_bind_token: binding.session_bind_token.clone(),
                    control_channel_uri: binding.control_channel_uri.clone(),
                    ..launch.clone()
                }),
                None => {
                    self.inner
                        .resume(key, spec, external_session_id, binding)
                        .await
                }
            };
            assert_ne!(
                self.boundary,
                Boundary::Accepted,
                "injected crash after the provider accepted"
            );
            launched
        })
    }

    fn reattach<'a>(
        &'a self,
        key: &'a SessionKey,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        self.inner.reattach(key, binding)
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
        .with_launch_specs(test_specs())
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
        let spec = LaunchSpec::default();
        let binding = SessionBinding::fresh(first.prepare(session, &spec).await.expect("prepare"));
        let launch = first
            .spawn(session, &spec, &binding)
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
            boundary,
            resume_with,
        });
        let crash_step = match boundary {
            Boundary::PreSpawn => Some(ResumeStep::Reserved),
            Boundary::Spawning | Boundary::Accepted => None,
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

/// A fixed spec, standing in for akortd's workspace resolver.
struct TestSpecs;

impl LaunchSpecSource for TestSpecs {
    fn launch_spec(
        &self,
        _state: &DaemonState,
        _key: &SessionKey,
    ) -> Result<LaunchSpec, WorkspaceError> {
        Ok(LaunchSpec {
            cwd: std::env::temp_dir(),
            ..LaunchSpec::default()
        })
    }
}

fn test_specs() -> Arc<dyn LaunchSpecSource> {
    Arc::new(TestSpecs)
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
            key: session.clone(),
            binding: persisted.binding().expect("binding persisted"),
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
    assert_eq!(
        hibernator.reconcile_on_boot().await.unwrap(),
        vec![(session.clone(), Reconciled::WarmReleased)],
        "a later boot finds the retried process gone and never relaunches it"
    );
    assert_eq!(launches(&adapter), 1);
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
}

/// Wakes a hibernated codex session and crashes after the provider accepted, before `record_launch`.
async fn crash_after_acceptance(
    label: &str,
) -> (Env, Arc<AkortDaemon>, SessionKey, Arc<FakeAdapter>) {
    let env = Env::new(label);
    let session = key("a1", "codex");
    let host = codex();
    let daemon = env
        .crash_at(&session, host.clone(), Boundary::Accepted, None)
        .await;
    (env, daemon, session, host)
}

#[tokio::test]
async fn fresh_daemon_reattaches_a_session_accepted_before_its_launch_was_recorded() {
    let (env, daemon, session, host) = crash_after_acceptance("resume-accepted").await;
    let persisted = get(&daemon, &session).await;
    assert_eq!(
        (persisted.state, persisted.launch_marker),
        (HandleState::Resuming, LaunchMarker::Spawning)
    );
    let binding = persisted
        .binding()
        .expect("attempt, token and URI persisted before the RPC");
    assert!(binding.control_channel_uri.is_some());
    assert_eq!(host.live_sessions(&session), 1, "the provider accepted");

    let outcomes = env
        .hibernator(&daemon, host.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(outcomes, vec![(session.clone(), Reconciled::Reattached)]);
    let handle = get(&daemon, &session).await;
    assert_eq!(
        (handle.state, handle.launch_marker, handle.session_gen),
        (
            HandleState::Warm,
            LaunchMarker::Running,
            binding.session_gen
        )
    );
    assert_eq!(handle.session_bind_token, Some(binding.session_bind_token));
    assert_eq!(
        launches(&host),
        2,
        "first launch and the accepted resume only"
    );
    assert_eq!(host.live_sessions(&session), 1);
}

#[tokio::test]
async fn fresh_daemon_refuses_reattach_when_the_live_binding_does_not_match() {
    let (env, daemon, session, host) = crash_after_acceptance("resume-accepted-mismatch").await;
    let mut tampered = get(&daemon, &session).await;
    tampered.session_bind_token = Some("bind:someone-else".into());
    store::write(&daemon, move |tx| store::put_handle(tx, &tampered))
        .await
        .unwrap();
    let outcomes = env
        .hibernator(&daemon, host.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(outcomes, vec![(session.clone(), Reconciled::RecoveryHold)]);
    assert_eq!(
        get(&daemon, &session).await.state,
        HandleState::RecoveryHold
    );
}

#[tokio::test]
async fn a_shared_host_launch_claiming_a_pid_is_held_and_never_recorded_or_signalled() {
    let env = Env::new("resume-shared-pid");
    let session = key("a1", "codex");
    let daemon = env.open();
    let (agent_id, pinned) = (session.agent_id.clone(), session.clone());
    store::write(&daemon, move |tx| {
        tx.put(v1::Agent {
            r#ref: Some(tx.make_ref("agents", &agent_id, 1)),
            state: Some(v1::AgentState::Waiting as i32),
            ..Default::default()
        });
        store::put_live_pin(tx, &pinned);
        let mut row = store::SessionHandle {
            key: pinned.clone(),
            external_session_id: Some("ext".into()),
            state: HandleState::Hibernated,
            process_gen: 1,
            session_gen: 1,
            resume_attempt_id: None,
            launch_marker: LaunchMarker::Idle,
            control_channel_uri: None,
            process_group_token: None,
            session_bind_token: None,
            last_delivered_ordinal: 0,
            last_activity_ms: 0,
            checkpoint_ref: None,
        };
        row.checkpoint_ref = Some("unused".into());
        store::put_handle(tx, &row)
    })
    .await
    .unwrap();
    let host = codex();
    let claims_pid = Arc::new(Crashing {
        inner: host.clone(),
        boundary: Boundary::Launched,
        resume_with: Some(SessionLaunch {
            pid: Some(std::process::id()),
            start_identity: Some("procfs:1".into()),
            external_session_id: "ext".into(),
            control_channel_uri: None,
            session_bind_token: String::new(),
            process_group_token: None,
        }),
    });
    let woke = env.hibernator(&daemon, claims_pid).wake(&session).await;
    assert!(
        matches!(
            woke,
            Err(akort_daemon::harness::hibernation::HibernationError::Pool(
                PoolError::BindingMismatch(_)
            ))
        ),
        "{woke:?}"
    );
    assert_eq!(
        get(&daemon, &session).await.state,
        HandleState::RecoveryHold
    );
    let process_id = store::session_process_id(&session);
    assert!(daemon.read(|s| s.get::<v1::OwnedProcess>(&process_id).is_none()));
    assert!(
        host.calls()
            .iter()
            .all(|call| !matches!(call, FakeCall::Terminate(_))),
        "a rejected launch's identities are never acted on"
    );
}

/// Seeds the live pin and agent of `session` with no session row, as dispatch finds a never-launched agent.
async fn unlaunched(env: &Env, session: &SessionKey) -> Arc<AkortDaemon> {
    let daemon = env.open();
    let (agent_id, pinned) = (session.agent_id.clone(), session.clone());
    store::write(&daemon, move |tx| {
        tx.put(v1::Agent {
            r#ref: Some(tx.make_ref("agents", &agent_id, 1)),
            state: Some(v1::AgentState::Waiting as i32),
            ..Default::default()
        });
        store::put_live_pin(tx, &pinned);
        Ok(())
    })
    .await
    .unwrap();
    daemon
}

async fn turn_fence(daemon: &AkortDaemon, agent: &str) -> store::TurnFence {
    let agent = agent.to_owned();
    store::write(daemon, move |tx| Ok(store::turn_fence(tx, &agent)))
        .await
        .unwrap()
}

#[tokio::test]
async fn launch_fresh_persists_its_binding_before_spawning_and_commits_warm() {
    let env = Env::new("fresh-launch");
    let session = key("a1", "codex");
    let daemon = unlaunched(&env, &session).await;
    let host = codex();
    let probe = Arc::new(Probe {
        inner: host.clone(),
        daemon: daemon.clone(),
        seen: std::sync::Mutex::new(None),
    });
    let hibernator = env.hibernator(&daemon, probe.clone());
    let fence = turn_fence(&daemon, "a1").await;
    let outcome = hibernator.launch_fresh(&session, fence).await.unwrap();
    let WakeOutcome::Resumed {
        launch,
        session_gen,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(session_gen, 1);
    let at_spawn = probe.seen.lock().unwrap().clone().expect("row at spawn");
    assert_eq!(
        (at_spawn.state, at_spawn.launch_marker),
        (HandleState::Resuming, LaunchMarker::Spawning)
    );
    assert!(at_spawn.is_fresh_attempt());
    assert_eq!(
        at_spawn.session_bind_token.as_ref(),
        Some(&launch.session_bind_token)
    );
    assert_eq!(at_spawn.control_channel_uri, launch.control_channel_uri);
    let warm = get(&daemon, &session).await;
    assert_eq!(
        (warm.state, warm.launch_marker),
        (HandleState::Warm, LaunchMarker::Running)
    );
    assert_eq!(
        hibernator.launch_fresh(&session, fence).await,
        Err(akort_daemon::harness::hibernation::HibernationError::Store(
            store::StoreError::Exists(session.clone())
        ))
    );
}

/// Crashes `launch_fresh` at `boundary` and reopens the daemon.
async fn crash_fresh(env: &Env, session: &SessionKey, boundary: Boundary) -> Arc<AkortDaemon> {
    let daemon = unlaunched(env, session).await;
    let crashing = Arc::new(Crashing {
        inner: claude(),
        boundary,
        resume_with: None,
    });
    let crash_step = match boundary {
        Boundary::PreSpawn => ResumeStep::Reserved,
        _ => ResumeStep::Spawning,
    };
    let fence = turn_fence(&daemon, &session.agent_id).await;
    let hibernator = Arc::new(env.hibernator(&daemon, crashing).with_resume_hook(Arc::new(
        move |step| assert_ne!(step, crash_step, "injected crash at {step:?}"),
    )));
    let target = session.clone();
    let crashed = tokio::spawn(async move { hibernator.launch_fresh(&target, fence).await }).await;
    assert!(crashed.is_err_and(|error| error.is_panic()));
    common::shutdown(daemon);
    env.open()
}

#[tokio::test]
async fn fresh_launch_crashed_at_pre_spawn_reverts_to_closed_without_launching() {
    let env = Env::new("fresh-prespawn");
    let session = key("a1", "claude");
    let daemon = crash_fresh(&env, &session, Boundary::PreSpawn).await;
    let crashed = get(&daemon, &session).await;
    assert_eq!(
        (crashed.state, crashed.launch_marker),
        (HandleState::Resuming, LaunchMarker::PreSpawn)
    );
    let adapter = claude();
    let outcomes = env
        .hibernator(&daemon, adapter.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(
        outcomes,
        vec![(session.clone(), Reconciled::FreshLaunchReverted)]
    );
    assert_eq!(get(&daemon, &session).await.state, HandleState::Closed);
    assert_eq!(launches(&adapter), 0);
    assert_eq!(admission(&daemon, "a1").await, Admission::Admit);
    let fence = turn_fence(&daemon, "a1").await;
    assert!(matches!(
        env.hibernator(&daemon, adapter.clone())
            .launch_fresh(&session, fence)
            .await,
        Ok(WakeOutcome::Resumed { .. })
    ));
    assert_eq!(
        launches(&adapter),
        1,
        "a closed revert relaunches on the next dispatch"
    );
}

#[tokio::test]
async fn fresh_launch_crashed_in_spawning_is_held_for_recovery() {
    let env = Env::new("fresh-spawning");
    let session = key("a1", "claude");
    let daemon = crash_fresh(&env, &session, Boundary::Spawning).await;
    let adapter = claude();
    let outcomes = env
        .hibernator(&daemon, adapter.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(outcomes, vec![(session.clone(), Reconciled::RecoveryHold)]);
    assert_eq!(launches(&adapter), 0);
    assert_eq!(
        admission(&daemon, "a1").await,
        Admission::Hold {
            reason: HoldReason::RecoveryHold
        }
    );
}

#[tokio::test]
async fn launch_refused_reverts_a_fresh_launch_and_surfaces_distinctly() {
    let env = Env::new("fresh-refused");
    let session = key("a1", "claude");
    let daemon = unlaunched(&env, &session).await;
    let adapter = claude();
    adapter.fail_next_launch(PoolError::LaunchRefused("ENOENT: claude".into()));
    let fence = turn_fence(&daemon, "a1").await;
    assert_eq!(
        env.hibernator(&daemon, adapter)
            .launch_fresh(&session, fence)
            .await,
        Err(akort_daemon::harness::hibernation::HibernationError::Pool(
            PoolError::LaunchRefused("ENOENT: claude".into())
        ))
    );
    assert_eq!(get(&daemon, &session).await.state, HandleState::Closed);
}

/// Records the persisted handle as the adapter sees it at spawn time.
struct Probe {
    inner: Arc<FakeAdapter>,
    daemon: Arc<AkortDaemon>,
    seen: std::sync::Mutex<Option<SessionHandle>>,
}

impl RuntimeAdapter for Probe {
    fn adapter_key(&self) -> &'static str {
        self.inner.adapter_key()
    }

    fn runtime_class(&self) -> RuntimeClass {
        self.inner.runtime_class()
    }

    fn prepare<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<Prepared, PoolError>> {
        self.inner.prepare(key, spec)
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            *self.seen.lock().unwrap() = Some(get(&self.daemon, key).await);
            self.inner.spawn(key, spec, binding).await
        })
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        external_session_id: &'a str,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        self.inner.resume(key, spec, external_session_id, binding)
    }

    fn reattach<'a>(
        &'a self,
        key: &'a SessionKey,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        self.inner.reattach(key, binding)
    }

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        self.inner.terminate(launch)
    }
}

/// A warm codex session started by `launch_fresh`, then a daemon restart.
async fn warm_then_restart(
    env: &Env,
    session: &SessionKey,
    host: &Arc<FakeAdapter>,
) -> Arc<AkortDaemon> {
    let daemon = unlaunched(env, session).await;
    let fence = turn_fence(&daemon, &session.agent_id).await;
    assert!(matches!(
        env.hibernator(&daemon, host.clone())
            .launch_fresh(session, fence)
            .await,
        Ok(WakeOutcome::Resumed { .. })
    ));
    common::shutdown(daemon);
    env.open()
}

#[tokio::test]
async fn boot_reattaches_warm_shared_host_sessions_before_any_launch() {
    let env = Env::new("warm-reattach");
    let session = key("a1", "codex");
    let host = codex();
    let daemon = warm_then_restart(&env, &session, &host).await;
    let prepares = host.prepares();
    let outcomes = env
        .hibernator(&daemon, host.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(
        outcomes,
        vec![(session.clone(), Reconciled::WarmReattached)]
    );
    assert_eq!(
        host.prepares(),
        prepares,
        "no host was prepared before reattach"
    );
    assert_eq!(launches(&host), 1);
    let handle = get(&daemon, &session).await;
    assert_eq!(handle.state, HandleState::Warm);
    assert!(host.calls().iter().any(|call| matches!(
        call,
        FakeCall::Reattach { binding, .. } if Some(binding) == handle.binding().as_ref()
    )));
}

#[tokio::test]
async fn warm_shared_host_session_the_live_host_does_not_report_is_held_not_respawned() {
    let env = Env::new("warm-unverified");
    let session = key("a1", "codex");
    let daemon = warm_then_restart(&env, &session, &codex()).await;
    let replaced = codex();
    let outcomes = env
        .hibernator(&daemon, replaced.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    assert_eq!(outcomes, vec![(session.clone(), Reconciled::RecoveryHold)]);
    assert_eq!(
        get(&daemon, &session).await.state,
        HandleState::RecoveryHold
    );
    assert_eq!(launches(&replaced), 0);
    assert_eq!(replaced.prepares(), 0);
}

#[derive(Debug, Clone, PartialEq)]
enum HostEvent {
    Prepare(SessionKey),
    Reattach(SessionKey),
}

/// Records prepare/reattach order: a prepare before a reattach on one account is a second host.
struct Ordered {
    inner: Arc<FakeAdapter>,
    events: std::sync::Mutex<Vec<HostEvent>>,
}

impl RuntimeAdapter for Ordered {
    fn adapter_key(&self) -> &'static str {
        self.inner.adapter_key()
    }

    fn runtime_class(&self) -> RuntimeClass {
        self.inner.runtime_class()
    }

    fn prepare<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<Prepared, PoolError>> {
        self.events
            .lock()
            .unwrap()
            .push(HostEvent::Prepare(key.clone()));
        self.inner.prepare(key, spec)
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        self.inner.spawn(key, spec, binding)
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        external_session_id: &'a str,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        self.inner.resume(key, spec, external_session_id, binding)
    }

    fn reattach<'a>(
        &'a self,
        key: &'a SessionKey,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        self.events
            .lock()
            .unwrap()
            .push(HostEvent::Reattach(key.clone()));
        self.inner.reattach(key, binding)
    }

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        self.inner.terminate(launch)
    }
}

fn resuming_row(
    key: &SessionKey,
    marker: LaunchMarker,
    binding: &SessionBinding,
    external: &str,
) -> SessionHandle {
    SessionHandle {
        key: key.clone(),
        external_session_id: Some(external.into()),
        state: HandleState::Resuming,
        process_gen: 1,
        session_gen: binding.session_gen,
        resume_attempt_id: Some(binding.resume_attempt_id.clone()),
        launch_marker: marker,
        control_channel_uri: binding.control_channel_uri.clone(),
        process_group_token: None,
        session_bind_token: Some(binding.session_bind_token.clone()),
        last_delivered_ordinal: 0,
        last_activity_ms: 0,
        checkpoint_ref: None,
    }
}

#[tokio::test]
async fn boot_reconnects_every_surviving_session_before_a_pre_spawn_retry_can_start_a_host() {
    let env = Env::new("boot-two-phase");
    let (retry, surviving) = (key("a1", "codex"), key("a2", "codex"));
    let daemon = env.open();
    let host = codex();
    let spec = LaunchSpec::default();
    let live = SessionBinding {
        resume_attempt_id: "attempt-b".into(),
        session_gen: 2,
        ..SessionBinding::fresh(host.prepare(&surviving, &spec).await.unwrap())
    };
    let launched = host.spawn(&surviving, &spec, &live).await.unwrap();
    let unstarted = SessionBinding {
        resume_attempt_id: "attempt-a".into(),
        session_gen: 2,
        control_channel_uri: None,
        ..SessionBinding::fresh(Prepared::default())
    };
    let rows = [
        resuming_row(&retry, LaunchMarker::PreSpawn, &unstarted, "ext-a"),
        resuming_row(
            &surviving,
            LaunchMarker::Spawning,
            &live,
            &launched.external_session_id,
        ),
    ];
    store::write(&daemon, move |tx| {
        for row in &rows {
            tx.put(v1::Agent {
                r#ref: Some(tx.make_ref("agents", &row.key.agent_id, 1)),
                state: Some(v1::AgentState::Waiting as i32),
                ..Default::default()
            });
            store::put_live_pin(tx, &row.key);
            store::put_handle(tx, row)?;
        }
        Ok(())
    })
    .await
    .unwrap();

    let ordered = Arc::new(Ordered {
        inner: host.clone(),
        events: std::sync::Mutex::new(Vec::new()),
    });
    let outcomes = env
        .hibernator(&daemon, ordered.clone())
        .reconcile_on_boot()
        .await
        .unwrap();
    let events = ordered.events.lock().unwrap().clone();
    let reattached = events
        .iter()
        .position(|event| *event == HostEvent::Reattach(surviving.clone()))
        .expect("the surviving session reattached");
    let prepared = events
        .iter()
        .position(|event| *event == HostEvent::Prepare(retry.clone()))
        .expect("the pre_spawn row retried");
    assert!(reattached < prepared, "{events:?}");
    assert_eq!(outcomes[0], (surviving.clone(), Reconciled::Reattached));
    assert!(
        matches!(&outcomes[1], (k, Reconciled::Retried(WakeOutcome::Resumed { .. })) if *k == retry),
        "{outcomes:?}"
    );
}

#[cfg(target_os = "linux")]
mod live_warm {
    use akort_daemon::process::{Liveness, ProcessHost, ProcfsHost};

    use super::*;

    /// A `sleep` reparented away from the test, so a reaper collects it once signalled.
    struct Detached(u32);

    impl Drop for Detached {
        fn drop(&mut self) {
            let _ = std::process::Command::new("kill")
                .args(["-9", &self.0.to_string()])
                .status();
        }
    }

    fn detached_sleep() -> (Detached, u32, String) {
        let output = std::process::Command::new("sh")
            .args(["-c", "sleep 30 >/dev/null 2>&1 & echo $!"])
            .output()
            .expect("spawn detached sleep");
        let pid: u32 = String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let identity = ProcfsHost::start_identity(pid).expect("start identity");
        (Detached(pid), pid, identity)
    }

    /// Boots once with a warm claude row recorded as `pid` under `identity`.
    async fn reconcile_warm_claude(
        label: &str,
        pid: u32,
        identity: &str,
    ) -> (Vec<(SessionKey, Reconciled)>, SessionHandle) {
        let env = Env::new(label);
        let session = key("a1", "claude");
        let daemon = unlaunched(&env, &session).await;
        let launch = SessionLaunch {
            pid: Some(pid),
            start_identity: Some(identity.to_owned()),
            external_session_id: "ext-alive".into(),
            control_channel_uri: None,
            session_bind_token: "bind".into(),
            process_group_token: None,
        };
        let stored = (session.clone(), launch);
        store::write(&daemon, move |tx| {
            store::create_warm(tx, &stored.0, &stored.1, 0)
        })
        .await
        .unwrap();
        let outcomes = env
            .hibernator(&daemon, claude())
            .reconcile_on_boot()
            .await
            .unwrap();
        (outcomes, get(&daemon, &session).await)
    }

    #[tokio::test]
    async fn boot_terminates_a_still_alive_warm_subprocess_then_releases_it() {
        let (_guard, pid, identity) = detached_sleep();
        assert_eq!(ProcfsHost.inspect(pid, &identity), Liveness::Alive);
        let (outcomes, handle) = reconcile_warm_claude("warm-alive", pid, &identity).await;
        assert_eq!(
            outcomes,
            vec![(key("a1", "claude"), Reconciled::WarmReleased)]
        );
        assert_ne!(ProcfsHost.inspect(pid, &identity), Liveness::Alive);
        assert_eq!(
            (handle.state, handle.external_session_id.as_deref()),
            (HandleState::Hibernated, Some("ext-alive"))
        );
    }

    #[tokio::test]
    async fn an_identity_from_another_boot_is_released_without_signalling_the_reused_pid() {
        let (_guard, pid, identity) = detached_sleep();
        let ticks = identity.rsplit_once(':').unwrap().1;
        let previous_boot = format!("procfs:00000000-0000-0000-0000-000000000000:{ticks}");
        let (outcomes, handle) =
            reconcile_warm_claude("warm-other-boot", pid, &previous_boot).await;
        assert_eq!(
            outcomes,
            vec![(key("a1", "claude"), Reconciled::WarmReleased)]
        );
        assert_eq!(handle.state, HandleState::Hibernated);
        assert_eq!(
            ProcfsHost.inspect(pid, &identity),
            Liveness::Alive,
            "the process now holding that pid was never signalled"
        );
    }

    #[tokio::test]
    async fn a_legacy_tick_only_identity_is_held_and_never_signalled() {
        let (_guard, pid, identity) = detached_sleep();
        let ticks = identity.rsplit_once(':').unwrap().1;
        let (outcomes, handle) =
            reconcile_warm_claude("warm-legacy-identity", pid, &format!("procfs:{ticks}")).await;
        assert_eq!(
            outcomes,
            vec![(key("a1", "claude"), Reconciled::RecoveryHold)]
        );
        assert_eq!(handle.state, HandleState::RecoveryHold);
        assert_eq!(ProcfsHost.inspect(pid, &identity), Liveness::Alive);
    }
}
