use std::sync::{Arc, Mutex};
use std::time::Duration;

use akort_daemon::AkortDaemon;
use akort_daemon::fixture::ids;
use akort_daemon::process::revocation::{
    DrainReport, ProcessSignaler, drain_process_effects, spawn_process_effects_worker,
};
use akort_daemon::process::{Liveness, ProcessHost};
use akort_daemon::v1;
use akort_daemon::v1::IssueCode;

use super::common::*;

const RIG: &str = "rig";

struct FakeHost(Mutex<Liveness>);

impl FakeHost {
    fn new(liveness: Liveness) -> Self {
        Self(Mutex::new(liveness))
    }

    fn set(&self, liveness: Liveness) {
        *self.0.lock().unwrap() = liveness;
    }
}

impl ProcessHost for FakeHost {
    fn inspect(&self, _pid: u32, _start_identity: &str) -> Liveness {
        *self.0.lock().unwrap()
    }
}

#[derive(Default)]
struct Recorder {
    killed: Mutex<Vec<u32>>,
    wake: Option<tokio::sync::mpsc::UnboundedSender<u32>>,
}

impl ProcessSignaler for Recorder {
    fn kill_group(&self, pid: u32) {
        self.killed.lock().unwrap().push(pid);
        if let Some(wake) = &self.wake {
            let _ = wake.send(pid);
        }
    }
}

async fn declare(daemon: &AkortDaemon, key: &str, capacity: u32) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::DeclareResourceRequest {
                meta: meta(local(), 0),
                resource_key: key.into(),
                capacity,
            },
        )
        .await
        .expect("declare resource")
}

async fn acquire(
    daemon: &AkortDaemon,
    key: &str,
    holder: &str,
    phase: Option<v1::LeasePhase>,
    plan_node_id: &str,
) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::AcquireLeaseRequest {
                meta: meta(local(), 0),
                resource_key: key.into(),
                holder_id: holder.into(),
                slots: 1,
                phase: phase.map(|p| p as i32),
                plan_node_id: plan_node_id.into(),
            },
        )
        .await
        .expect("acquire lease")
}

async fn force(daemon: &AkortDaemon, lease_id: &str, fence: u64, confirm: bool) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::ForceReleaseRequest {
                meta: meta(local(), 0),
                lease_id: lease_id.into(),
                fence,
                confirmation_ref: Some(v1::Ref {
                    kind: "operator".into(),
                    id: "confirm-1".into(),
                    ..Default::default()
                }),
                confirm_quiesced: confirm,
            },
        )
        .await
        .expect("force release")
}

async fn release(daemon: &AkortDaemon, lease_id: &str, fence: u64) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::ReleaseLeaseRequest {
                meta: meta(local(), 0),
                lease_id: lease_id.into(),
                fence,
            },
        )
        .await
        .expect("release lease")
}

async fn register(daemon: &AkortDaemon, id: &str, agent: &str, pid: u32, env: &str) {
    daemon
        .register_process(v1::OwnedProcess {
            r#ref: Some(v1::Ref {
                kind: "processes".into(),
                id: id.into(),
                revision: 1,
                environment_id: env.into(),
            }),
            environment_id: env.into(),
            agent_id: agent.into(),
            pid,
            start_identity: format!("procfs:{pid}"),
            command_label: "verify".into(),
            started_at: None,
        })
        .await
        .expect("register process");
}

fn lease_ref(receipt: &v1::Receipt) -> (String, u64) {
    assert_eq!(phase(receipt), v1::ReceiptPhase::Completed, "{receipt:?}");
    let lease = receipt.result.as_ref().expect("lease ref");
    (lease.id.clone(), receipt.revision)
}

fn lease(daemon: &AkortDaemon, id: &str) -> Option<v1::Lease> {
    daemon.read(|s| s.get::<v1::Lease>(id).cloned())
}

fn holder_lease(daemon: &AkortDaemon, holder: &str) -> Option<v1::Lease> {
    daemon.read(|s| {
        s.rows::<v1::Lease>()
            .values()
            .find(|l| l.holder_id == holder && l.resource_key == RIG)
            .cloned()
    })
}

fn waiters(daemon: &AkortDaemon) -> usize {
    daemon.read(|s| {
        s.rows::<v1::Waiter>()
            .values()
            .filter(|w| w.resource_key == RIG)
            .count()
    })
}

fn outbox_state(daemon: &AkortDaemon, key: &str) -> Option<String> {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    conn.query_row(
        "SELECT state FROM outbox WHERE intent_key = ?1",
        [key],
        |row| row.get(0),
    )
    .ok()
}

fn ledger(daemon: &AkortDaemon, key: &str) -> Option<(String, Option<String>)> {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    conn.query_row(
        "SELECT state, outcome FROM effect_ledger WHERE effect_key = ?1",
        [key],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .ok()
}

fn revoking(lease: &v1::Lease) -> bool {
    lease.revoking && lease.state == Some(v1::LeaseState::Revoking as i32)
}

/// A holder on `rig` (capacity 1) with a queued VERIFY waiter, forced into REVOKING.
async fn forced_rig(
    daemon: &AkortDaemon,
    holder: &str,
    process: Option<(&str, u32, &str)>,
) -> (String, u64) {
    assert_accepted(&declare(daemon, RIG, 1).await);
    if let Some((id, pid, env)) = process {
        register(daemon, id, holder, pid, env).await;
    }
    let (lease_id, fence) = lease_ref(&acquire(daemon, RIG, holder, None, "").await);
    let queued = acquire(
        daemon,
        RIG,
        "agent-rev-next",
        Some(v1::LeasePhase::Verify),
        ids::NODE_MOBILE_BUNDLE,
    )
    .await;
    assert_eq!(phase(&queued), v1::ReceiptPhase::Accepted, "{queued:?}");
    let forced = force(daemon, &lease_id, fence, false).await;
    assert_eq!(phase(&forced), v1::ReceiptPhase::Accepted, "{forced:?}");
    assert!(forced.revision > fence);
    (lease_id, forced.revision)
}

async fn drain(
    daemon: &AkortDaemon,
    host: &FakeHost,
    signaler: &Recorder,
    retries: bool,
) -> DrainReport {
    drain_process_effects(daemon, host, signaler, retries)
        .await
        .expect("drain process effects")
}

#[tokio::test]
async fn exclusive_resource_is_required_only_for_verify_and_gate_phases() {
    let dir = TestDir::new("lease-phase");
    let daemon = open_seeded(&dir, clock());
    assert_rejected(
        &declare(&daemon, "ios-01", 0).await,
        IssueCode::InvalidArgument,
    );
    assert_accepted(&declare(&daemon, "ios-01", 1).await);
    let node = ids::NODE_MOBILE_BUNDLE;
    for phase in [None, Some(v1::LeasePhase::Build)] {
        assert_rejected(
            &acquire(&daemon, "ios-01", "agent-rev-a", phase, node).await,
            IssueCode::GateBlocked,
        );
    }
    let build_compile = acquire(
        &daemon,
        "compile",
        "agent-rev-a",
        Some(v1::LeasePhase::Build),
        node,
    )
    .await;
    assert_eq!(phase(&build_compile), v1::ReceiptPhase::Completed);
    let verify = acquire(
        &daemon,
        "ios-01",
        "agent-rev-a",
        Some(v1::LeasePhase::Verify),
        node,
    )
    .await;
    assert_eq!(phase(&verify), v1::ReceiptPhase::Completed);
    let gate = acquire(
        &daemon,
        "ios-01",
        "agent-rev-b",
        Some(v1::LeasePhase::Gate),
        node,
    )
    .await;
    assert_eq!(
        phase(&gate),
        v1::ReceiptPhase::Accepted,
        "queued behind capacity 1"
    );

    assert_accepted(&declare(&daemon, "ios-01", 2).await);
    let promoted = daemon.read(|s| {
        s.rows::<v1::Lease>()
            .values()
            .find(|l| l.resource_key == "ios-01" && l.holder_id == "agent-rev-b")
            .cloned()
    });
    let promoted = promoted.expect("raised capacity promotes the waiter");
    assert_eq!(promoted.phase, Some(v1::LeasePhase::Gate as i32));
    assert_eq!(promoted.plan_node_id, node);
    shutdown(daemon);
}

#[tokio::test]
async fn force_release_fences_revoking_without_promotion() {
    let dir = TestDir::new("lease-revoking");
    let daemon = open_seeded(&dir, clock());
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a", None).await;

    let held = lease(&daemon, &lease_id).expect("lease still occupies capacity");
    assert!(revoking(&held));
    assert_eq!(held.fence, fence);
    assert!(
        holder_lease(&daemon, "agent-rev-next").is_none(),
        "no promotion at force time"
    );
    assert_eq!(waiters(&daemon), 1);
    assert_eq!(
        outbox_state(&daemon, &format!("lease_revocation:{lease_id}:{fence}")).as_deref(),
        Some("pending")
    );

    assert_rejected(
        &release(&daemon, &lease_id, fence).await,
        IssueCode::GateBlocked,
    );
    assert_rejected(
        &release(&daemon, &lease_id, fence - 1).await,
        IssueCode::RevisionConflict,
    );
    assert_rejected(
        &acquire(&daemon, RIG, "agent-rev-a", None, "").await,
        IssueCode::GateBlocked,
    );
    let other = acquire(&daemon, RIG, "agent-rev-other", None, "").await;
    assert_eq!(
        phase(&other),
        v1::ReceiptPhase::Accepted,
        "other holders queue"
    );
    assert_eq!(waiters(&daemon), 2);
    shutdown(daemon);
}

#[tokio::test]
async fn exited_or_reused_holder_settles_and_promotes_preserving_phase() {
    for (name, liveness, outcome) in [
        ("exited", Liveness::Exited, "exited"),
        ("reused", Liveness::Reused, "reused"),
    ] {
        let dir = TestDir::new(&format!("lease-settle-{name}"));
        let daemon = open_seeded(&dir, clock());
        let process = ("proc-rev-a", 900_001, ids::ENV_LOCAL);
        let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a", Some(process)).await;
        let (host, signaler) = (FakeHost::new(liveness), Recorder::default());

        let report = drain(&daemon, &host, &signaler, false).await;
        assert_eq!(report.retries_pending, 0);
        assert!(lease(&daemon, &lease_id).is_none(), "{name}");
        let promoted = holder_lease(&daemon, "agent-rev-next").expect("waiter promoted");
        assert_eq!(promoted.phase, Some(v1::LeasePhase::Verify as i32));
        assert_eq!(promoted.plan_node_id, ids::NODE_MOBILE_BUNDLE);
        assert!(promoted.fence > fence);
        let key = format!("lease_revocation:{lease_id}:{fence}");
        assert_eq!(
            ledger(&daemon, &key),
            Some(("settled".into(), Some(outcome.into())))
        );
        assert_eq!(outbox_state(&daemon, &key).as_deref(), Some("done"));
        assert!(signaler.killed.lock().unwrap().is_empty());
        shutdown(daemon);
    }
}

#[tokio::test]
async fn alive_holder_gets_an_identity_keyed_kill_and_a_retry_attempt() {
    let dir = TestDir::new("lease-alive");
    let daemon = open_seeded(&dir, clock());
    let process = ("proc-rev-a", 900_002, ids::ENV_LOCAL);
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a", Some(process)).await;
    let (host, signaler) = (FakeHost::new(Liveness::Alive), Recorder::default());

    let report = drain(&daemon, &host, &signaler, false).await;
    assert_eq!(report.retries_pending, 1);
    let kill = "kill:proc-rev-a:procfs:900002";
    let retry = format!("lease_revocation:{lease_id}:{fence}:1");
    assert_eq!(outbox_state(&daemon, kill).as_deref(), Some("pending"));
    assert_eq!(outbox_state(&daemon, &retry).as_deref(), Some("pending"));
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(holder_lease(&daemon, "agent-rev-next").is_none());

    let report = drain(&daemon, &host, &signaler, false).await;
    assert_eq!(
        report.retries_pending, 1,
        "retries wait for the backoff timer"
    );
    assert_eq!(*signaler.killed.lock().unwrap(), vec![900_002]);
    assert_eq!(
        ledger(&daemon, kill),
        Some(("settled".into(), Some("signaled".into())))
    );

    host.set(Liveness::Exited);
    let report = drain(&daemon, &host, &signaler, true).await;
    assert_eq!(report.retries_pending, 0);
    assert!(lease(&daemon, &lease_id).is_none());
    assert!(holder_lease(&daemon, "agent-rev-next").is_some());
    assert_eq!(
        ledger(&daemon, &retry),
        Some(("settled".into(), Some("exited".into())))
    );
    shutdown(daemon);
}

#[tokio::test]
async fn unknown_local_liveness_stays_fenced_without_operator_escape() {
    let dir = TestDir::new("lease-unknown");
    let daemon = open_seeded(&dir, clock());
    let process = ("proc-rev-a", 900_003, ids::ENV_LOCAL);
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a", Some(process)).await;
    let (host, signaler) = (FakeHost::new(Liveness::Unknown), Recorder::default());

    let report = drain(&daemon, &host, &signaler, true).await;
    assert_eq!(report.retries_pending, 1);
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(signaler.killed.lock().unwrap().is_empty());
    assert_eq!(
        outbox_state(&daemon, "kill:proc-rev-a:procfs:900003"),
        None,
        "unknown never kills"
    );
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(holder_lease(&daemon, "agent-rev-next").is_none());
    shutdown(daemon);
}

#[tokio::test]
async fn no_local_process_waits_for_confirm_quiesced_at_current_fence() {
    for (name, process) in [
        ("agent-only", None),
        ("remote", Some(("proc-rev-remote", 900_004, "env-studio"))),
    ] {
        let dir = TestDir::new(&format!("lease-confirm-{name}"));
        let daemon = open_seeded(&dir, clock());
        let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a", process).await;
        let (host, signaler) = (FakeHost::new(Liveness::Exited), Recorder::default());

        let report = drain(&daemon, &host, &signaler, true).await;
        assert_eq!(report.retries_pending, 0);
        let key = format!("lease_revocation:{lease_id}:{fence}");
        assert!(
            revoking(&lease(&daemon, &lease_id).expect("awaits the operator")),
            "{name}"
        );
        assert_eq!(outbox_state(&daemon, &key).as_deref(), Some("done"));
        assert_eq!(ledger(&daemon, &key), Some(("claimed".into(), None)));

        assert_rejected(
            &force(&daemon, &lease_id, fence - 1, true).await,
            IssueCode::RevisionConflict,
        );
        assert!(lease(&daemon, &lease_id).is_some());
        assert_accepted(&force(&daemon, &lease_id, fence, true).await);
        assert!(lease(&daemon, &lease_id).is_none());
        let promoted = holder_lease(&daemon, "agent-rev-next").expect("promoted");
        assert_eq!(promoted.phase, Some(v1::LeasePhase::Verify as i32));
        assert_eq!(
            ledger(&daemon, &key),
            Some(("settled".into(), Some("operator_quiesced".into())))
        );
        shutdown(daemon);
    }
}

#[tokio::test]
async fn kill_process_commit_wakes_the_worker_without_a_timer() {
    let dir = TestDir::new("lease-wake");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-wake-1",
        "agent-rev-a",
        900_011,
        ids::ENV_LOCAL,
    )
    .await;
    register(
        &daemon,
        "proc-wake-2",
        "agent-rev-a",
        900_012,
        ids::ENV_LOCAL,
    )
    .await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let signaler = Arc::new(Recorder {
        wake: Some(tx),
        ..Default::default()
    });
    let worker = spawn_process_effects_worker(
        daemon.clone(),
        Arc::new(FakeHost::new(Liveness::Alive)),
        signaler.clone(),
    );
    for (id, pid) in [("proc-wake-1", 900_011), ("proc-wake-2", 900_012)] {
        let receipt = daemon
            .submit(
                &owner(),
                v1::KillProcessRequest {
                    meta: meta(local(), 0),
                    process_ref: Some(v1::Ref {
                        kind: "processes".into(),
                        id: id.into(),
                        revision: 1,
                        environment_id: ids::ENV_LOCAL.into(),
                    }),
                    start_identity: format!("procfs:{pid}"),
                },
            )
            .await
            .expect("kill process");
        assert_eq!(phase(&receipt), v1::ReceiptPhase::Accepted, "{receipt:?}");
        let signaled = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("commit notify woke the idle worker")
            .expect("signal");
        assert_eq!(signaled, pid);
    }
    daemon.shutdown();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker exits on shutdown")
        .expect("worker join");
}
