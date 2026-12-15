use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use akort_daemon::AkortDaemon;
use akort_daemon::fixture::ids;
use akort_daemon::process::revocation::{
    DrainReport, ProcessSignal, ProcessSignaler, drain_process_effects,
    spawn_process_effects_worker,
};
use akort_daemon::process::{Liveness, ProcessHost, SignalOutcome, require_phase_lease};
use akort_daemon::v1;
use akort_daemon::v1::IssueCode;

use super::common::*;

const RIG: &str = "rig";

#[derive(Clone)]
struct Entry {
    identity: String,
    pgid: u32,
    unknown: bool,
    stopped: bool,
}

impl Entry {
    fn new(start: u64, pgid: u32) -> Self {
        Self {
            identity: format!("procfs:{start}"),
            pgid,
            unknown: false,
            stopped: false,
        }
    }
}

/// A point in the worker's interaction with the host where a script may change the process table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Inspect(u32),
    /// A group scan has just read this pid; later (higher) pids are read after the script runs.
    Scanned {
        pgid: u32,
        pid: u32,
    },
    Signal(u32, ProcessSignal),
}

type Script = Box<dyn FnMut(Event, &mut BTreeMap<u32, Entry>) + Send>;

/// A scripted, identity-aware process table: the pid's *current* occupant decides liveness and who a signal
/// reaches, and a script may fork, exit or replace processes between any two host operations.
#[derive(Default)]
struct Table {
    procs: Mutex<BTreeMap<u32, Entry>>,
    killed: Mutex<Vec<(u32, String)>>,
    refused: Mutex<Vec<(u32, String)>>,
    fail_signals: Mutex<bool>,
    /// SIGKILL fails for these pids (SIGSTOP still lands).
    stubborn: Mutex<Vec<u32>>,
    script: Mutex<Option<Script>>,
    wake: Option<tokio::sync::mpsc::UnboundedSender<u32>>,
}

/// Forks `child` into `parent`'s group unless `parent` is stopped (a stopped process cannot fork).
fn fork(procs: &mut BTreeMap<u32, Entry>, parent: u32, child: u32, start: u64) {
    if let Some(entry) = procs.get(&parent).filter(|entry| !entry.stopped) {
        let pgid = entry.pgid;
        procs.insert(child, Entry::new(start, pgid));
    }
}

impl Table {
    fn spawn(&self, pid: u32, start: u64, pgid: u32) {
        self.procs
            .lock()
            .unwrap()
            .insert(pid, Entry::new(start, pgid));
    }

    fn exit(&self, pid: u32) {
        self.procs.lock().unwrap().remove(&pid);
    }

    fn mark_unknown(&self, pid: u32) {
        self.procs.lock().unwrap().get_mut(&pid).unwrap().unknown = true;
    }

    fn script(&self, script: impl FnMut(Event, &mut BTreeMap<u32, Entry>) + Send + 'static) {
        *self.script.lock().unwrap() = Some(Box::new(script));
    }

    fn run_script(&self, event: Event, procs: &mut BTreeMap<u32, Entry>) {
        if let Some(script) = self.script.lock().unwrap().as_mut() {
            script(event, procs);
        }
    }

    fn alive(&self) -> Vec<u32> {
        self.procs.lock().unwrap().keys().copied().collect()
    }

    fn killed(&self) -> Vec<u32> {
        self.killed
            .lock()
            .unwrap()
            .iter()
            .map(|(pid, _)| *pid)
            .collect()
    }
}

impl ProcessHost for Table {
    fn inspect(&self, pid: u32, start_identity: &str) -> Liveness {
        let mut procs = self.procs.lock().unwrap();
        self.run_script(Event::Inspect(pid), &mut procs);
        match procs.get(&pid) {
            None => Liveness::Exited,
            Some(entry) if entry.unknown => Liveness::Unknown,
            Some(entry) if entry.identity == start_identity => Liveness::Alive,
            Some(_) => Liveness::Reused,
        }
    }

    /// Reads the table pid by pid, like a `/proc` walk, so the script can change it mid-scan.
    fn group_members(&self, pgid: u32) -> Option<Vec<(u32, String)>> {
        let mut members = Vec::new();
        let mut cursor = 0;
        loop {
            let mut procs = self.procs.lock().unwrap();
            let Some((&pid, entry)) = procs.range(cursor..).next() else {
                break;
            };
            cursor = pid + 1;
            if entry.pgid == pgid {
                members.push((pid, entry.identity.clone()));
                self.run_script(Event::Scanned { pgid, pid }, &mut procs);
            }
        }
        Some(members)
    }
}

impl ProcessSignaler for Table {
    fn signal(&self, pid: u32, start_identity: &str, signal: ProcessSignal) -> SignalOutcome {
        let mut procs = self.procs.lock().unwrap();
        self.run_script(Event::Signal(pid, signal), &mut procs);
        let stubborn =
            signal == ProcessSignal::Kill && self.stubborn.lock().unwrap().contains(&pid);
        if *self.fail_signals.lock().unwrap() || stubborn {
            return SignalOutcome::Failed("EPERM".into());
        }
        match procs.get_mut(&pid) {
            Some(entry) if entry.unknown => SignalOutcome::Failed("identity unknown".into()),
            Some(entry) if entry.identity == start_identity => {
                match signal {
                    ProcessSignal::Stop => entry.stopped = true,
                    ProcessSignal::Cont => entry.stopped = false,
                    ProcessSignal::Kill => {
                        procs.remove(&pid);
                        self.killed
                            .lock()
                            .unwrap()
                            .push((pid, start_identity.to_owned()));
                        if let Some(wake) = &self.wake {
                            let _ = wake.send(pid);
                        }
                    }
                }
                SignalOutcome::Signaled
            }
            Some(_) => {
                self.refused
                    .lock()
                    .unwrap()
                    .push((pid, start_identity.to_owned()));
                SignalOutcome::NotRunning
            }
            None => SignalOutcome::NotRunning,
        }
    }
}

/// Crashes the worker between claim and settlement.
struct PanicHost;

impl ProcessHost for PanicHost {
    fn inspect(&self, _pid: u32, _start_identity: &str) -> Liveness {
        panic!("worker crashed after claiming");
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

async fn acquire_slots(
    daemon: &AkortDaemon,
    key: &str,
    holder: &str,
    slots: u32,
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
                slots,
                phase: phase.map(|p| p as i32),
                plan_node_id: plan_node_id.into(),
            },
        )
        .await
        .expect("acquire lease")
}

async fn acquire(
    daemon: &AkortDaemon,
    key: &str,
    holder: &str,
    phase: Option<v1::LeasePhase>,
    plan_node_id: &str,
) -> v1::Receipt {
    acquire_slots(daemon, key, holder, 1, phase, plan_node_id).await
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

fn owned(id: &str, agent: &str, pid: u32, start: u64, env: &str) -> v1::OwnedProcess {
    v1::OwnedProcess {
        r#ref: Some(v1::Ref {
            kind: "processes".into(),
            id: id.into(),
            revision: 1,
            environment_id: env.into(),
        }),
        environment_id: env.into(),
        agent_id: agent.into(),
        pid,
        start_identity: format!("procfs:{start}"),
        command_label: "verify".into(),
        started_at: None,
    }
}

async fn register(daemon: &AkortDaemon, id: &str, agent: &str, pid: u32, start: u64, env: &str) {
    daemon
        .register_process(owned(id, agent, pid, start, env))
        .await
        .expect("register process");
}

async fn kill_request(daemon: &AkortDaemon, id: &str, start: u64) -> v1::Receipt {
    daemon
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
                start_identity: format!("procfs:{start}"),
            },
        )
        .await
        .expect("kill process")
}

fn lease_ref(receipt: &v1::Receipt) -> (String, u64) {
    assert_eq!(phase(receipt), v1::ReceiptPhase::Completed, "{receipt:?}");
    let lease = receipt.result.as_ref().expect("lease ref");
    (lease.id.clone(), receipt.revision)
}

fn lease(daemon: &AkortDaemon, id: &str) -> Option<v1::Lease> {
    daemon.read(|s| s.get::<v1::Lease>(id).cloned())
}

fn holder_lease(daemon: &AkortDaemon, key: &str, holder: &str) -> Option<v1::Lease> {
    daemon.read(|s| {
        s.rows::<v1::Lease>()
            .values()
            .find(|l| l.holder_id == holder && l.resource_key == key)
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

fn ledger_conn(daemon: &AkortDaemon) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger")
}

fn outbox_state(daemon: &AkortDaemon, key: &str) -> Option<String> {
    ledger_conn(daemon)
        .query_row(
            "SELECT state FROM outbox WHERE intent_key = ?1",
            [key],
            |row| row.get(0),
        )
        .ok()
}

fn ledger(daemon: &AkortDaemon, key: &str) -> Option<(String, Option<String>)> {
    ledger_conn(daemon)
        .query_row(
            "SELECT state, outcome FROM effect_ledger WHERE effect_key = ?1",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()
}

fn claim_generation(daemon: &AkortDaemon, key: &str) -> i64 {
    ledger_conn(daemon)
        .query_row(
            "SELECT claim_generation FROM effect_ledger WHERE effect_key = ?1",
            [key],
            |row| row.get(0),
        )
        .expect("ledger row")
}

fn pending_kills(daemon: &AkortDaemon) -> Vec<String> {
    let conn = ledger_conn(daemon);
    let mut stmt = conn
        .prepare("SELECT intent_key FROM outbox WHERE kind = 'kill_process' AND state = 'pending' ORDER BY intent_key")
        .expect("prepare");
    stmt.query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<Vec<String>, _>>()
        .expect("rows")
}

/// `(pid, phase)` of every identity in the roster an intent carries.
fn roster(daemon: &AkortDaemon, key: &str) -> Vec<(u32, String)> {
    let body: Vec<u8> = ledger_conn(daemon)
        .query_row(
            "SELECT payload FROM outbox WHERE intent_key = ?1",
            [key],
            |row| row.get(0),
        )
        .expect("intent");
    let fence: serde_json::Value = serde_json::from_slice(&body).expect("roster payload");
    fence["roster"]
        .as_array()
        .expect("roster")
        .iter()
        .map(|member| {
            let phase = &member["phase"];
            let name = phase
                .as_str()
                .map(str::to_owned)
                .or_else(|| phase.as_object()?.keys().next().cloned())
                .expect("phase");
            let pid = member["identity"]["pid"].as_u64().expect("pid");
            (u32::try_from(pid).expect("pid fits"), name)
        })
        .collect()
}

fn insert_intent(daemon: &AkortDaemon, key: &str, kind: &str, target: (&str, &str), body: &[u8]) {
    rusqlite::Connection::open(daemon.database_path())
        .expect("ledger")
        .execute(
            "INSERT INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0)",
            rusqlite::params![key, kind, target.0, target.1, body],
        )
        .expect("queue a legacy intent");
}

fn revoking(lease: &v1::Lease) -> bool {
    lease.revoking && lease.state == Some(v1::LeaseState::Revoking as i32)
}

/// `holder` holds `rig` (capacity 1) with a queued VERIFY waiter, then is forced REVOKING.
async fn forced_rig(daemon: &AkortDaemon, holder: &str) -> (String, u64) {
    assert_accepted(&declare(daemon, RIG, 1).await);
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

async fn drain(daemon: &AkortDaemon, table: &Table, retries: bool) -> DrainReport {
    drain_process_effects(daemon, table, table, retries)
        .await
        .expect("drain process effects")
}

fn assert_promoted(daemon: &AkortDaemon) {
    let promoted = holder_lease(daemon, RIG, "agent-rev-next").expect("waiter promoted");
    assert_eq!(promoted.phase, Some(v1::LeasePhase::Verify as i32));
    assert_eq!(promoted.plan_node_id, ids::NODE_MOBILE_BUNDLE);
}

#[tokio::test]
async fn build_is_optional_and_verify_gate_require_an_active_matching_lease() {
    let dir = TestDir::new("lease-phase");
    let daemon = open_seeded(&dir, clock());
    let node = ids::NODE_MOBILE_BUNDLE;
    let env = ids::ENV_LOCAL;
    let check = |phase| daemon.read(|s| require_phase_lease(s, env, node, phase));
    assert_rejected(
        &declare(&daemon, "ios-01", 0).await,
        IssueCode::InvalidArgument,
    );
    assert_accepted(&declare(&daemon, "ios-01", 1).await);

    assert!(check(v1::LeasePhase::Build).is_ok(), "BUILD needs no lease");
    let unbound = daemon
        .read(|s| require_phase_lease(s, env, ids::NODE_LOCATION_STREAM, v1::LeasePhase::Verify));
    assert!(
        unbound.is_ok(),
        "a node without an exclusive_resource needs no lease"
    );
    let blocked = check(v1::LeasePhase::Verify).expect_err("VERIFY without a lease");
    assert_eq!(blocked.code(), Some(IssueCode::GateBlocked));
    assert_eq!(
        blocked.issue().blockers.as_ref().map(|b| b.kind.as_str()),
        Some("exclusive_resource_lease_required")
    );

    let build = acquire(
        &daemon,
        "ios-01",
        "agent-rev-a",
        Some(v1::LeasePhase::Build),
        node,
    )
    .await;
    let (build_id, build_fence) = lease_ref(&build);
    assert!(
        check(v1::LeasePhase::Verify).is_err(),
        "a BUILD lease does not cover VERIFY"
    );
    assert_accepted(&release(&daemon, &build_id, build_fence).await);

    let verify = acquire(
        &daemon,
        "ios-01",
        "agent-rev-a",
        Some(v1::LeasePhase::Verify),
        node,
    )
    .await;
    let (verify_id, verify_fence) = lease_ref(&verify);
    assert!(check(v1::LeasePhase::Verify).is_ok());
    assert!(check(v1::LeasePhase::Gate).is_err(), "phase must match");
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

    assert_eq!(
        phase(&force(&daemon, &verify_id, verify_fence, false).await),
        v1::ReceiptPhase::Accepted
    );
    assert!(
        check(v1::LeasePhase::Verify).is_err(),
        "a REVOKING lease is not active"
    );

    assert_accepted(&declare(&daemon, "ios-01", 3).await);
    let promoted =
        holder_lease(&daemon, "ios-01", "agent-rev-b").expect("raised capacity promotes");
    assert_eq!(promoted.phase, Some(v1::LeasePhase::Gate as i32));
    assert!(check(v1::LeasePhase::Gate).is_ok());
    shutdown(daemon);
}

#[tokio::test]
async fn capacity_arithmetic_never_overflows_in_acquire_or_promotion() {
    let dir = TestDir::new("lease-overflow");
    let daemon = open_seeded(&dir, clock());
    assert_accepted(&declare(&daemon, "huge", u32::MAX).await);
    let (full_id, full_fence) =
        lease_ref(&acquire_slots(&daemon, "huge", "agent-rev-a", u32::MAX, None, "").await);
    let queued = acquire(&daemon, "huge", "agent-rev-b", None, "").await;
    assert_eq!(
        phase(&queued),
        v1::ReceiptPhase::Accepted,
        "no room left: queue"
    );
    assert_accepted(&declare(&daemon, "huge", u32::MAX).await);
    assert!(holder_lease(&daemon, "huge", "agent-rev-b").is_none());
    assert_accepted(&release(&daemon, &full_id, full_fence).await);
    assert!(holder_lease(&daemon, "huge", "agent-rev-b").is_some());
    shutdown(daemon);
}

#[tokio::test]
async fn force_release_fences_revoking_without_promotion_and_fences_new_work() {
    let dir = TestDir::new("lease-revoking");
    let daemon = open_seeded(&dir, clock());
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;

    let held = lease(&daemon, &lease_id).expect("lease still occupies capacity");
    assert!(revoking(&held));
    assert_eq!(held.fence, fence);
    assert!(
        holder_lease(&daemon, RIG, "agent-rev-next").is_none(),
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
    daemon
        .register_process(owned(
            "proc-late",
            "agent-rev-a",
            900_090,
            90,
            ids::ENV_LOCAL,
        ))
        .await
        .expect_err("a REVOKING holder may not register new work");
    shutdown(daemon);
}

#[tokio::test]
async fn every_lease_bound_process_must_quiesce_before_promotion() {
    let dir = TestDir::new("lease-all-processes");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(900_001, 10, 900_001);
    register(
        &daemon,
        "proc-old",
        "agent-rev-a",
        900_001,
        10,
        ids::ENV_LOCAL,
    )
    .await;
    register(
        &daemon,
        "proc-new",
        "agent-rev-a",
        900_002,
        20,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;

    let report = drain(&daemon, &table, false).await;
    assert_eq!(
        report.retries_pending, 1,
        "the older process was signalled and awaits its re-check"
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(holder_lease(&daemon, RIG, "agent-rev-next").is_none());
    assert_eq!(table.killed(), vec![900_001]);
    assert!(
        pending_kills(&daemon).is_empty(),
        "one kill path: no side intents"
    );
    assert_eq!(
        (
            outbox_state(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
            ledger(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        ),
        (Some("pending".into()), Some(("claimed".into(), None))),
        "retried in place: one row per fence"
    );
    assert_eq!(
        roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        vec![(900_002, "Quiescent".into()), (900_001, "Signaled".into())]
    );

    let report = drain(&daemon, &table, true).await;
    assert_eq!(report.retries_pending, 0);
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    assert_eq!(
        ledger(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        Some(("settled".into(), Some("quiescent".into())))
    );
    shutdown(daemon);
}

#[tokio::test]
async fn a_dead_leader_with_a_surviving_child_is_not_quiescent_until_the_child_is_killed() {
    let dir = TestDir::new("lease-orphan");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(900_100, 100, 900_100);
    table.spawn(900_101, 150, 900_100);
    table.stubborn.lock().unwrap().push(900_101);
    register(
        &daemon,
        "proc-leader",
        "agent-rev-a",
        900_100,
        100,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;

    assert_eq!(drain(&daemon, &table, false).await.retries_pending, 1);
    assert_eq!(
        roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        vec![(900_100, "Signaled".into()), (900_101, "Signaling".into())],
        "the alive leader anchors its group: both are rostered, the child survived its first signal"
    );
    assert_eq!(table.killed(), vec![900_100]);

    table.stubborn.lock().unwrap().clear();
    drain(&daemon, &table, true).await;
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert_eq!(
        table.killed(),
        vec![900_100, 900_101],
        "a rostered member keeps continuity"
    );

    drain(&daemon, &table, true).await;
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    assert!(table.refused.lock().unwrap().is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn a_reused_pgid_whose_new_leader_left_children_is_never_signalled() {
    let dir = TestDir::new("lease-pgid-reuse");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-gone",
        "agent-rev-a",
        900_700,
        100,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    table.spawn(900_701, 300, 900_700);
    table.spawn(900_702, 400, 900_700);

    for retries in [false, true] {
        assert_eq!(drain(&daemon, &table, retries).await.retries_pending, 0);
    }
    assert!(table.killed().is_empty() && table.refused.lock().unwrap().is_empty());
    assert!(pending_kills(&daemon).is_empty());
    assert!(revoking(
        &lease(&daemon, &lease_id).expect("fenced for the operator")
    ));
    assert!(holder_lease(&daemon, RIG, "agent-rev-next").is_none());
    let key = format!("lease_revocation:{lease_id}:{fence}");
    assert_eq!(outbox_state(&daemon, &key).as_deref(), Some("done"));
    assert_eq!(ledger(&daemon, &key), Some(("claimed".into(), None)));

    let released = force(&daemon, &lease_id, fence, true).await;
    assert_accepted(&released);
    let observation = released.result.as_ref().expect("orphaned observation ref");
    assert_eq!(
        (observation.kind.as_str(), observation.id.as_str()),
        ("observations", "orphaned:proc-gone:900700:procfs:100"),
        "the proof names the full identity, never the PGID"
    );
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    assert!(table.killed().is_empty());
    shutdown(daemon);
}

async fn force_as(
    daemon: &AkortDaemon,
    actor: &akort_daemon::Actor,
    lease_id: &str,
    fence: u64,
) -> tonic::Status {
    daemon
        .submit(
            actor,
            v1::ForceReleaseRequest {
                meta: Some(v1::CommandMeta {
                    client_request_id: rid(),
                    target: Some(local()),
                    expected_revision: 0,
                    device_id: actor.device.clone(),
                }),
                lease_id: lease_id.into(),
                fence,
                confirmation_ref: Some(v1::Ref {
                    kind: "operator".into(),
                    id: "confirm-1".into(),
                    ..Default::default()
                }),
                confirm_quiesced: true,
            },
        )
        .await
        .expect_err("only the owner may confirm quiescence")
}

#[tokio::test]
async fn only_the_owner_may_release_an_orphaned_fence() {
    let dir = TestDir::new("lease-orphan-owner");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-gone",
        "agent-rev-a",
        900_700,
        100,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    table.spawn(900_701, 300, 900_700);
    drain(&daemon, &table, true).await;

    let device = akort_daemon::Actor::device("principal-owner", ids::DEVICE_PHONE);
    let denied = force_as(&daemon, &device, &lease_id, fence).await;
    assert_eq!(denied.code(), tonic::Code::PermissionDenied, "{denied}");
    assert!(
        denied
            .message()
            .contains("owner-only command ForceReleaseRequest"),
        "{denied}"
    );

    let worker = ids::AGENT_MAP_VIEW;
    let (role, epoch, pin) = daemon.read(|s| {
        (
            s.get::<v1::Agent>(worker)
                .expect("fixture agent")
                .role_key
                .clone(),
            s.internal.missions[ids::MISSION_LIVE].owner_epoch,
            s.tables.pins.get(worker).map_or(0, |p| p.generation),
        )
    });
    rusqlite::Connection::open(daemon.database_path())
        .expect("ledger")
        .execute(
            "INSERT INTO agent_tokens (token_id, agent_id, role_key, mission_id, owner_epoch, pin_generation, secret_digest, revoked) VALUES ('tok-rev', ?1, ?2, ?3, ?4, ?5, 'digest', 0)",
            rusqlite::params![worker, role, ids::MISSION_LIVE, epoch as i64, pin as i64],
        )
        .expect("seed agent token");
    let agent = akort_daemon::Actor::agent(
        "tok-rev",
        worker,
        role.as_str(),
        ids::MISSION_LIVE,
        epoch,
        pin,
    );
    let denied = force_as(&daemon, &agent, &lease_id, fence).await;
    assert_eq!(denied.code(), tonic::Code::PermissionDenied, "{denied}");
    assert!(
        denied
            .message()
            .contains("not authorized for ForceReleaseRequest"),
        "{denied}"
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));

    assert_accepted(&force(&daemon, &lease_id, fence, true).await);
    assert!(lease(&daemon, &lease_id).is_none());
    assert!(
        table.killed().is_empty(),
        "nothing in the orphaned group is ever signalled"
    );
    shutdown(daemon);
}

#[tokio::test]
async fn a_reused_pid_is_never_signalled() {
    let dir = TestDir::new("lease-reused");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(900_201, 999, 900_201);
    table.spawn(900_202, 999, 900_202);
    register(
        &daemon,
        "proc-kill",
        "agent-rev-z",
        900_201,
        10,
        ids::ENV_LOCAL,
    )
    .await;
    register(
        &daemon,
        "proc-holder",
        "agent-rev-a",
        900_202,
        20,
        ids::ENV_LOCAL,
    )
    .await;

    assert_eq!(
        phase(&kill_request(&daemon, "proc-kill", 10).await),
        v1::ReceiptPhase::Accepted
    );
    let (lease_id, _) = forced_rig(&daemon, "agent-rev-a").await;
    drain(&daemon, &table, true).await;
    assert!(
        table.killed().is_empty(),
        "both pids now name different processes"
    );
    assert_eq!(
        ledger(&daemon, "kill:proc-kill:900201:procfs:10"),
        Some(("settled".into(), Some("quiescent".into())))
    );
    assert!(
        lease(&daemon, &lease_id).is_none(),
        "a reused holder pid proves quiescence"
    );
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn transient_kill_failures_stay_retryable_and_ack_the_real_result() {
    let dir = TestDir::new("lease-kill-retry");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(900_301, 30, 900_301);
    register(
        &daemon,
        "proc-k",
        "agent-rev-a",
        900_301,
        30,
        ids::ENV_LOCAL,
    )
    .await;
    assert_eq!(
        phase(&kill_request(&daemon, "proc-k", 30).await),
        v1::ReceiptPhase::Accepted
    );

    *table.fail_signals.lock().unwrap() = true;
    let report = drain(&daemon, &table, false).await;
    assert_eq!(report.retries_pending, 1);
    let key = "kill:proc-k:900301:procfs:30";
    assert_eq!(ledger(&daemon, key), Some(("claimed".into(), None)));
    assert_eq!(outbox_state(&daemon, key).as_deref(), Some("pending"));
    assert_eq!(roster(&daemon, key), vec![(900_301, "Signaling".into())]);
    assert_eq!(
        drain(&daemon, &table, false).await.retries_pending,
        1,
        "retries wait for the timer"
    );

    *table.fail_signals.lock().unwrap() = false;
    drain(&daemon, &table, true).await;
    assert_eq!(table.killed(), vec![900_301]);
    assert_eq!(
        ledger(&daemon, key),
        Some(("claimed".into(), None)),
        "re-checked before it settles"
    );
    drain(&daemon, &table, true).await;
    assert_eq!(
        ledger(&daemon, key),
        Some(("settled".into(), Some("quiescent".into())))
    );
    shutdown(daemon);
}

#[tokio::test]
async fn unknown_local_liveness_stays_fenced_without_operator_escape() {
    let dir = TestDir::new("lease-unknown");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(900_003, 3, 900_003);
    table.mark_unknown(900_003);
    register(
        &daemon,
        "proc-rev-a",
        "agent-rev-a",
        900_003,
        3,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;

    for retries in [true, true] {
        assert_eq!(drain(&daemon, &table, retries).await.retries_pending, 1);
    }
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(pending_kills(&daemon).is_empty(), "unknown never kills");
    assert_eq!(
        outbox_state(&daemon, &format!("lease_revocation:{lease_id}:{fence}")).as_deref(),
        Some("pending"),
        "each unknown observation keeps a retry attempt"
    );
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(holder_lease(&daemon, RIG, "agent-rev-next").is_none());
    shutdown(daemon);
}

#[tokio::test]
async fn no_local_process_waits_for_confirm_quiesced_at_current_fence() {
    for (name, remote) in [("agent-only", false), ("remote", true)] {
        let dir = TestDir::new(&format!("lease-confirm-{name}"));
        let daemon = open_seeded(&dir, clock());
        if remote {
            register(
                &daemon,
                "proc-remote",
                "agent-rev-a",
                900_004,
                4,
                "env-studio",
            )
            .await;
        }
        let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
        let table = Table::default();

        assert_eq!(drain(&daemon, &table, true).await.retries_pending, 0);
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
        assert_promoted(&daemon);
        assert_eq!(
            ledger(&daemon, &key),
            Some(("settled".into(), Some("operator_quiesced".into())))
        );
        shutdown(daemon);
    }
}

#[tokio::test]
async fn confirm_quiesced_rechecks_current_local_registrations() {
    let dir = TestDir::new("lease-confirm-recheck");
    let daemon = open_seeded(&dir, clock());
    daemon
        .plan_add_node(
            ids::MISSION_LIVE,
            "atlas-app",
            v1::PlanNode {
                id: "lane-rev".into(),
                kind: Some(v1::PlanNodeKind::Lane as i32),
                owner: "agent-rev-owner-a".into(),
                ..Default::default()
            },
        )
        .await
        .expect("add lane");
    register(
        &daemon,
        "proc-owner-b",
        "agent-rev-owner-b",
        900_401,
        41,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "lane-rev").await;
    let table = Table::default();
    table.spawn(900_401, 41, 900_401);
    drain(&daemon, &table, true).await;
    assert!(revoking(
        &lease(&daemon, &lease_id).expect("parked for the operator")
    ));

    let edit = daemon
        .submit(
            &owner(),
            v1::EditNodeRequest {
                meta: meta(node("lane-rev"), node_revision(&daemon, "lane-rev")),
                patch_ref: Some(v1::Ref {
                    kind: "owner".into(),
                    id: "agent-rev-owner-b".into(),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("edit owner");
    assert_accepted(&edit);
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );
    assert!(revoking(
        &lease(&daemon, &lease_id).expect("a local process is now bound")
    ));

    // The way out: a plain ForceRelease re-arms the parked revocation onto the new roster.
    let rearmed = force(&daemon, &lease_id, fence, false).await;
    assert_eq!(phase(&rearmed), v1::ReceiptPhase::Accepted, "{rearmed:?}");
    drain(&daemon, &table, true).await;
    drain(&daemon, &table, false).await;
    assert_eq!(table.killed(), vec![900_401]);
    drain(&daemon, &table, true).await;
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn each_retry_rebinds_processes_registered_to_the_current_owner() {
    let dir = TestDir::new("lease-rebind");
    let daemon = open_seeded(&dir, clock());
    daemon
        .plan_add_node(
            ids::MISSION_LIVE,
            "atlas-app",
            v1::PlanNode {
                id: "lane-rebind".into(),
                kind: Some(v1::PlanNodeKind::Lane as i32),
                owner: "agent-rev-owner-a".into(),
                ..Default::default()
            },
        )
        .await
        .expect("add lane");
    register(
        &daemon,
        "proc-a",
        "agent-rev-owner-a",
        900_601,
        61,
        ids::ENV_LOCAL,
    )
    .await;
    register(
        &daemon,
        "proc-b",
        "agent-rev-owner-b",
        900_602,
        62,
        ids::ENV_LOCAL,
    )
    .await;
    let table = Table::default();
    table.spawn(900_601, 61, 900_601);
    table.spawn(900_602, 62, 900_602);
    let (lease_id, fence) = forced_rig(&daemon, "lane-rebind").await;
    drain(&daemon, &table, false).await;
    assert_eq!(table.killed(), vec![900_601]);

    let edit = daemon
        .submit(
            &owner(),
            v1::EditNodeRequest {
                meta: meta(node("lane-rebind"), node_revision(&daemon, "lane-rebind")),
                patch_ref: Some(v1::Ref {
                    kind: "owner".into(),
                    id: "agent-rev-owner-b".into(),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("edit owner");
    assert_accepted(&edit);
    drain(&daemon, &table, true).await;
    drain(&daemon, &table, false).await;
    assert_eq!(
        table.killed(),
        vec![900_601, 900_602],
        "the new owner's process is lease-bound too"
    );
    drain(&daemon, &table, true).await;
    assert!(lease(&daemon, &lease_id).is_none());
    assert!(ledger(&daemon, &format!("lease_revocation:{lease_id}:{fence}")).is_some());
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn a_crashed_claim_is_reclaimed_and_settled() {
    let dir = TestDir::new("lease-reclaim");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-c",
        "agent-rev-a",
        900_501,
        51,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let key = format!("lease_revocation:{lease_id}:{fence}");

    let crashed = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let signaler = Table::default();
            drain_process_effects(&daemon, &PanicHost, &signaler, true).await
        })
        .await
    };
    assert!(crashed.expect_err("worker crashed").is_panic());
    assert_eq!(outbox_state(&daemon, &key).as_deref(), Some("claimed"));
    assert_eq!(ledger(&daemon, &key), Some(("claimed".into(), None)));

    let table = Table::default();
    drain(&daemon, &table, true).await;
    assert_eq!(
        claim_generation(&daemon, &key),
        2,
        "reclaimed under a new generation"
    );
    assert_eq!(
        ledger(&daemon, &key),
        Some(("settled".into(), Some("quiescent".into())))
    );
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    shutdown(daemon);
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
        11,
        ids::ENV_LOCAL,
    )
    .await;
    register(
        &daemon,
        "proc-wake-2",
        "agent-rev-a",
        900_012,
        12,
        ids::ENV_LOCAL,
    )
    .await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let table = Arc::new(Table {
        wake: Some(tx),
        ..Default::default()
    });
    table.spawn(900_011, 11, 900_011);
    table.spawn(900_012, 12, 900_012);
    let worker = spawn_process_effects_worker(daemon.clone(), table.clone(), table.clone());
    for (id, pid, start) in [("proc-wake-1", 900_011, 11), ("proc-wake-2", 900_012, 12)] {
        let receipt = kill_request(&daemon, id, start).await;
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

#[cfg(target_os = "linux")]
#[test]
fn signal_verified_refuses_a_mismatched_identity_and_kills_the_verified_process() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    use akort_daemon::process::{ProcfsHost, signal_verified};

    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let pid = child.id();
    let identity = ProcfsHost::start_identity(pid).expect("identity");
    let members = ProcfsHost.group_members(pid).expect("enumerable /proc");
    assert_eq!(members, vec![(pid, identity.clone())]);

    let reused = "procfs:1";
    assert_eq!(
        signal_verified(pid, reused, rustix::process::Signal::KILL),
        SignalOutcome::NotRunning
    );
    assert_eq!(
        ProcfsHost.inspect(pid, &identity),
        Liveness::Alive,
        "never signalled"
    );

    assert_eq!(
        signal_verified(pid, &identity, rustix::process::Signal::KILL),
        SignalOutcome::Signaled
    );
    let status = child.wait().expect("reap");
    assert_eq!(status.signal(), Some(9));
}

#[tokio::test]
async fn mcp_lease_acquire_carries_phase_and_plan_node() {
    let dir = TestDir::new("lease-mcp-phase");
    let daemon = open_seeded(&dir, clock());
    assert_accepted(&declare(&daemon, "ios-01", 1).await);
    let node = ids::NODE_MOBILE_BUNDLE;
    let result = akort_daemon::mcp::dispatch_builtin_tool(
        &daemon,
        &owner(),
        "akort.lease_manage",
        serde_json::json!({
            "action": "acquire",
            "resource_key": "ios-01",
            "holder_id": "agent-rev-mcp",
            "phase": "verify",
            "plan_node_id": node,
        }),
    )
    .await
    .expect("mcp acquire");
    assert!(!result.is_error, "{:?}", result.payload);
    let lease = holder_lease(&daemon, "ios-01", "agent-rev-mcp").expect("granted");
    assert_eq!(lease.phase, Some(v1::LeasePhase::Verify as i32));
    assert_eq!(lease.plan_node_id, node);
    assert!(
        daemon
            .read(|s| require_phase_lease(s, ids::ENV_LOCAL, node, v1::LeasePhase::Verify))
            .is_ok()
    );
    let bad = akort_daemon::mcp::dispatch_builtin_tool(
        &daemon,
        &owner(),
        "akort.lease_manage",
        serde_json::json!({
            "action": "acquire",
            "resource_key": "ios-01",
            "holder_id": "agent-rev-mcp-2",
            "phase": "deploy",
        }),
    )
    .await;
    assert!(bad.is_err(), "unknown phase is rejected");
    shutdown(daemon);
}

#[tokio::test]
async fn mcp_contract_publish_is_served() {
    let dir = TestDir::new("lease-mcp-publish");
    let daemon = open_seeded(&dir, clock());
    let result = akort_daemon::mcp::dispatch_builtin_tool(
        &daemon,
        &owner(),
        "akort.contract_manage",
        serde_json::json!({
            "action": "publish",
            "node_id": ids::NODE_MOBILE_BUNDLE,
            "name": "bundle-api",
            "expected_version": 0,
            "signature_ref": { "kind": "artifacts", "id": "sig-1" },
        }),
    )
    .await
    .expect("mcp publish dispatch");
    assert!(!result.is_error, "{:?}", result.payload);
    let published = daemon.read(|s| {
        s.rows::<v1::Contract>()
            .values()
            .any(|c| c.name == "bundle-api" && c.version == 1)
    });
    assert!(published);
    shutdown(daemon);
}

/// Re-points `id` at a new pid the way the harness launcher does: a raw `processes` write, no `register_process`.
async fn relaunch_under_ref(daemon: &AkortDaemon, id: &str, agent: &str, pid: u32, start: u64) {
    let process = owned(id, agent, pid, start, ids::ENV_LOCAL);
    daemon
        .host(move |tx| {
            tx.put(process);
            Ok(())
        })
        .await
        .expect("host")
        .expect("relaunch");
}

#[tokio::test]
async fn a_replacement_pid_under_the_same_ref_is_bound_and_must_quiesce_before_settle() {
    let dir = TestDir::new("lease-ref-relaunch");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(900_801, 81, 900_801);
    table.spawn(900_802, 82, 900_802);
    register(
        &daemon,
        "proc-s",
        "agent-rev-a",
        900_801,
        81,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    relaunch_under_ref(&daemon, "proc-s", "agent-rev-a", 900_802, 82).await;
    table.stubborn.lock().unwrap().push(900_802);

    drain(&daemon, &table, false).await;
    assert_eq!(
        roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        vec![(900_801, "Signaled".into()), (900_802, "Signaling".into())],
        "the new identity joins the roster beside the captured one"
    );
    assert_eq!(table.killed(), vec![900_801]);

    drain(&daemon, &table, true).await;
    assert!(
        revoking(&lease(&daemon, &lease_id).expect("still fenced")),
        "the captured pid is gone but the replacement is alive"
    );
    assert!(holder_lease(&daemon, RIG, "agent-rev-next").is_none());
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );

    table.stubborn.lock().unwrap().clear();
    drain(&daemon, &table, true).await;
    assert_eq!(table.killed(), vec![900_801, 900_802]);
    drain(&daemon, &table, true).await;
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn a_captured_unknown_blocks_confirm_after_reassignment_and_a_moved_lane_or_fence_rejects() {
    let dir = TestDir::new("lease-confirm-union");
    let daemon = open_seeded(&dir, clock());
    daemon
        .plan_add_node(
            ids::MISSION_LIVE,
            "atlas-app",
            v1::PlanNode {
                id: "lane-unk".into(),
                kind: Some(v1::PlanNodeKind::Lane as i32),
                owner: "agent-rev-owner-a".into(),
                ..Default::default()
            },
        )
        .await
        .expect("add lane");
    register(
        &daemon,
        "proc-u",
        "agent-rev-owner-a",
        900_901,
        91,
        ids::ENV_LOCAL,
    )
    .await;
    let table = Table::default();
    table.spawn(900_901, 91, 900_901);
    table.mark_unknown(900_901);
    let (lease_id, fence) = forced_rig(&daemon, "lane-unk").await;
    assert_eq!(drain(&daemon, &table, true).await.retries_pending, 1);

    let edit = daemon
        .submit(
            &owner(),
            v1::EditNodeRequest {
                meta: meta(node("lane-unk"), node_revision(&daemon, "lane-unk")),
                patch_ref: Some(v1::Ref {
                    kind: "owner".into(),
                    id: "agent-rev-owner-b".into(),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("edit owner");
    assert_accepted(&edit);
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );

    // The next attempt rebinds to the new owner but keeps the captured Unknown identity.
    assert_eq!(drain(&daemon, &table, true).await.retries_pending, 1);
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );
    assert_rejected(
        &force(&daemon, &lease_id, fence - 1, true).await,
        IssueCode::RevisionConflict,
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
    assert!(holder_lease(&daemon, RIG, "agent-rev-next").is_none());
    assert!(table.killed().is_empty(), "unknown is never signalled");
    shutdown(daemon);
}

#[tokio::test]
async fn a_direct_kill_signals_verified_group_members_and_never_a_non_continuous_group() {
    let dir = TestDir::new("kill-group");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(901_001, 101, 901_001);
    table.spawn(901_002, 102, 901_001);
    table.spawn(901_003, 102, 901_001);
    register(
        &daemon,
        "proc-g",
        "agent-rev-z",
        901_001,
        101,
        ids::ENV_LOCAL,
    )
    .await;
    assert_eq!(
        phase(&kill_request(&daemon, "proc-g", 101).await),
        v1::ReceiptPhase::Accepted
    );
    drain(&daemon, &table, false).await;
    assert_eq!(
        table.killed(),
        vec![901_001, 901_002, 901_003],
        "leader and both same-tick children, each by its own identity"
    );
    drain(&daemon, &table, true).await;
    assert_eq!(
        ledger(&daemon, "kill:proc-g:901001:procfs:101"),
        Some(("settled".into(), Some("quiescent".into())))
    );

    // The registered leader is gone and its PGID now holds an unrelated group.
    register(
        &daemon,
        "proc-h",
        "agent-rev-z",
        901_100,
        110,
        ids::ENV_LOCAL,
    )
    .await;
    table.spawn(901_101, 300, 901_100);
    assert_eq!(
        phase(&kill_request(&daemon, "proc-h", 110).await),
        v1::ReceiptPhase::Accepted
    );
    assert_eq!(drain(&daemon, &table, true).await.retries_pending, 0);
    assert_eq!(table.killed(), vec![901_001, 901_002, 901_003]);
    assert!(table.refused.lock().unwrap().is_empty());
    assert_eq!(
        ledger(&daemon, "kill:proc-h:901100:procfs:110"),
        Some(("settled".into(), Some("orphaned".into())))
    );
    table.exit(901_101);
    shutdown(daemon);
}

#[tokio::test]
async fn siblings_with_an_equal_start_tick_are_distinct_roster_identities() {
    let dir = TestDir::new("lease-sibling-keys");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(902_000, 200, 902_000);
    table.spawn(902_001, 250, 902_000);
    table.spawn(902_002, 250, 902_000);
    register(
        &daemon,
        "proc-sib",
        "agent-rev-a",
        902_000,
        200,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;

    drain(&daemon, &table, false).await;
    assert_eq!(
        roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        vec![
            (902_000, "Signaled".into()),
            (902_001, "Signaled".into()),
            (902_002, "Signaled".into()),
        ]
    );
    assert_eq!(table.killed(), vec![902_000, 902_001, 902_002]);
    drain(&daemon, &table, true).await;
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn a_legacy_pre_pid_kill_key_still_decodes_and_drains() {
    let dir = TestDir::new("kill-legacy-key");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(903_000, 120, 903_000);
    register(
        &daemon,
        "proc-legacy",
        "agent-rev-z",
        903_000,
        120,
        ids::ENV_LOCAL,
    )
    .await;
    let legacy_key = "kill:proc-legacy:procfs:120";
    rusqlite::Connection::open(daemon.database_path())
        .expect("ledger")
        .execute(
            "INSERT INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor)
             VALUES (?1, 'kill_process', 'processes', 'proc-legacy', ?2, 'pending', 0)",
            rusqlite::params![
                legacy_key,
                br#"{"pid":903000,"start_identity":"procfs:120","origin":{"Request":{"attempt":0}}}"#.to_vec()
            ],
        )
        .expect("queue a legacy kill intent");

    drain(&daemon, &table, false).await;
    assert_eq!(table.killed(), vec![903_000]);
    drain(&daemon, &table, true).await;
    assert_eq!(
        ledger(&daemon, legacy_key),
        Some(("settled".into(), Some("quiescent".into())))
    );
    assert_eq!(outbox_state(&daemon, legacy_key).as_deref(), Some("done"));
    shutdown(daemon);
}

/// Signals the first identity through the table, then crashes the worker before the attempt concludes.
struct CrashAfterFirstSignal(Arc<Table>, std::sync::atomic::AtomicBool);

impl ProcessSignaler for CrashAfterFirstSignal {
    fn signal(&self, pid: u32, start_identity: &str, signal: ProcessSignal) -> SignalOutcome {
        if signal == ProcessSignal::Kill && self.1.swap(true, std::sync::atomic::Ordering::SeqCst) {
            panic!("worker crashed after the leader signal");
        }
        self.0.signal(pid, start_identity, signal)
    }
}

#[tokio::test]
async fn a_reclaimed_direct_group_kill_keeps_its_roster_and_kills_the_survivors() {
    let dir = TestDir::new("kill-group-reclaim");
    let daemon = open_seeded(&dir, clock());
    let table = Arc::new(Table::default());
    table.spawn(904_000, 400, 904_000);
    table.spawn(904_001, 401, 904_000);
    table.spawn(904_002, 402, 904_000);
    register(
        &daemon,
        "proc-grp",
        "agent-rev-z",
        904_000,
        400,
        ids::ENV_LOCAL,
    )
    .await;
    assert_eq!(
        phase(&kill_request(&daemon, "proc-grp", 400).await),
        v1::ReceiptPhase::Accepted
    );
    let key = "kill:proc-grp:904000:procfs:400";

    let crashed = {
        let (daemon, table) = (daemon.clone(), table.clone());
        tokio::spawn(async move {
            let signaler = CrashAfterFirstSignal(table.clone(), Default::default());
            drain_process_effects(&daemon, table.as_ref(), &signaler, true).await
        })
        .await
    };
    assert!(crashed.expect_err("worker crashed").is_panic());
    assert_eq!(table.killed(), vec![904_000]);
    assert_eq!(outbox_state(&daemon, key).as_deref(), Some("claimed"));
    assert_eq!(
        roster(&daemon, key),
        vec![
            (904_000, "Signaling".into()),
            (904_001, "Signaling".into()),
            (904_002, "Signaling".into()),
        ],
        "the verified group was written ahead of the first signal"
    );

    // Reclaimed: the leader is gone, but the rostered survivors anchor the group and are killed.
    drain(&daemon, &table, true).await;
    assert_eq!(table.killed(), vec![904_000, 904_001, 904_002]);
    assert!(table.refused.lock().unwrap().is_empty());
    assert_eq!(claim_generation(&daemon, key), 2);
    drain(&daemon, &table, true).await;
    assert_eq!(
        ledger(&daemon, key),
        Some(("settled".into(), Some("quiescent".into())))
    );
    shutdown(daemon);
}

#[tokio::test]
async fn an_orphan_proof_is_not_inherited_by_a_replacement_under_the_same_pgid() {
    let dir = TestDir::new("lease-orphan-inherit");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-gone",
        "agent-rev-a",
        900_700,
        100,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    table.spawn(900_701, 300, 900_700);
    drain(&daemon, &table, true).await;
    assert!(revoking(
        &lease(&daemon, &lease_id).expect("parked as orphaned")
    ));

    // The orphaned group empties and the launcher starts a replacement whose pid reuses the PGID number.
    table.exit(900_701);
    relaunch_under_ref(&daemon, "proc-next", "agent-rev-a", 900_700, 500).await;
    table.spawn(900_700, 500, 900_700);
    assert_rejected(
        &force(&daemon, &lease_id, fence, true).await,
        IssueCode::GateBlocked,
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));

    let rearmed = force(&daemon, &lease_id, fence, false).await;
    assert_eq!(phase(&rearmed), v1::ReceiptPhase::Accepted, "{rearmed:?}");
    drain(&daemon, &table, true).await;
    assert_eq!(
        table.killed(),
        vec![900_700],
        "the replacement, by its own identity"
    );
    drain(&daemon, &table, true).await;
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn confirm_reads_the_numerically_latest_attempt_past_nine() {
    // Fences written before in-place retries kept one row per attempt; `:9` sorts after `:10` as text.
    for (orphaned_at, unknown_at, accepted) in [(10, 9, true), (9, 10, false)] {
        let dir = TestDir::new(&format!("lease-attempt-order-{orphaned_at}"));
        let daemon = open_seeded(&dir, clock());
        register(
            &daemon,
            "proc-n",
            "agent-rev-a",
            905_000,
            50,
            ids::ENV_LOCAL,
        )
        .await;
        let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
        let base = format!("lease_revocation:{lease_id}:{fence}");
        let row = |attempt: u64, phase: serde_json::Value| {
            let body = serde_json::json!({
                "lease_id": lease_id, "fence": fence, "holder_id": "agent-rev-a", "holder_owner": "",
                "attempt": attempt,
                "roster": [{
                    "identity": {
                        "process_ref": "proc-n", "environment_id": ids::ENV_LOCAL, "pid": 905_000,
                        "start_identity": "procfs:50", "pgid": 905_000,
                    },
                    "phase": phase,
                }],
            });
            serde_json::to_vec(&body).expect("encode")
        };
        let conn = rusqlite::Connection::open(daemon.database_path()).expect("ledger");
        conn.execute(
            "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
            [&base],
        )
        .expect("retire attempt 0");
        for (attempt, phase) in [
            (orphaned_at, serde_json::json!({ "Orphaned": orphaned_at })),
            (unknown_at, serde_json::json!({ "Unknown": unknown_at })),
        ] {
            conn.execute(
                "INSERT INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor)
                 VALUES (?1, 'lease_revocation', 'leases', ?2, ?3, 'done', 0)",
                rusqlite::params![format!("{base}:{attempt}"), lease_id, row(attempt, phase)],
            )
            .expect("legacy attempt row");
        }
        let confirmed = force(&daemon, &lease_id, fence, true).await;
        if accepted {
            assert_accepted(&confirmed);
            assert!(lease(&daemon, &lease_id).is_none());
        } else {
            assert_rejected(&confirmed, IssueCode::GateBlocked);
            assert!(revoking(&lease(&daemon, &lease_id).expect("still fenced")));
        }
        shutdown(daemon);
    }
}

#[tokio::test]
async fn legacy_binary_kill_and_json_revocation_payloads_decode_and_drain() {
    let dir = TestDir::new("legacy-payloads");
    let daemon = open_seeded(&dir, clock());
    let table = Table::default();
    table.spawn(906_000, 60, 906_000);
    table.spawn(906_100, 61, 906_100);
    table.spawn(906_101, 62, 906_100);
    register(
        &daemon,
        "proc-bin",
        "agent-rev-z",
        906_000,
        60,
        ids::ENV_LOCAL,
    )
    .await;
    let binary_key = "kill:proc-bin:procfs:60";
    insert_intent(
        &daemon,
        binary_key,
        "kill_process",
        ("processes", "proc-bin"),
        &906_000u32.to_le_bytes(),
    );

    register(
        &daemon,
        "proc-r2",
        "agent-rev-a",
        906_100,
        61,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let base = format!("lease_revocation:{lease_id}:{fence}");
    let legacy = serde_json::json!({
        "lease_id": lease_id, "fence": fence, "attempt": 0, "holder_id": "agent-rev-a",
        "holder_owner": "",
        "processes": [{
            "process_ref": "proc-r2", "environment_id": ids::ENV_LOCAL, "pid": 906_100,
            "start_identity": "procfs:61", "known_members": [[906_101, "procfs:62"]],
        }],
    });
    rusqlite::Connection::open(daemon.database_path())
        .expect("ledger")
        .execute(
            "UPDATE outbox SET payload = ?2 WHERE intent_key = ?1",
            rusqlite::params![base, serde_json::to_vec(&legacy).expect("encode")],
        )
        .expect("rewrite as a legacy payload");

    drain(&daemon, &table, false).await;
    assert_eq!(table.killed(), vec![906_000, 906_100, 906_101]);
    drain(&daemon, &table, true).await;
    assert_eq!(
        ledger(&daemon, binary_key),
        Some(("settled".into(), Some("quiescent".into())))
    );
    assert!(lease(&daemon, &lease_id).is_none());
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn a_leader_that_forks_after_the_scan_and_exits_before_inspection_never_releases_capacity() {
    let dir = TestDir::new("freeze-fork-exit");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-fx",
        "agent-rev-a",
        910_000,
        1,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    table.spawn(910_000, 1, 910_000);
    let mut scanned = false;
    let mut done = false;
    table.script(move |event, procs| match event {
        Event::Scanned { .. } => scanned = true,
        Event::Inspect(910_000) if scanned && !done => {
            done = true;
            fork(procs, 910_000, 910_001, 2);
            procs.remove(&910_000);
        }
        _ => {}
    });

    for retries in [false, true, true] {
        drain(&daemon, &table, retries).await;
    }
    assert!(
        revoking(&lease(&daemon, &lease_id).expect("never released")),
        "the scan that saw the leader predates its fork"
    );
    assert!(holder_lease(&daemon, RIG, "agent-rev-next").is_none());
    assert_eq!(
        roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        vec![(910_000, "Orphaned".into())],
        "the child is not provably the leader's: parked for the Owner, never signalled"
    );
    assert_eq!(table.alive(), vec![910_001]);
    assert!(table.killed().is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn a_child_forked_between_scan_and_signal_is_frozen_and_killed_before_a_direct_kill_settles()
{
    let dir = TestDir::new("freeze-fork-signal");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-fs",
        "agent-rev-z",
        910_100,
        1,
        ids::ENV_LOCAL,
    )
    .await;
    let table = Table::default();
    table.spawn(910_100, 1, 910_100);
    let mut forked = false;
    table.script(move |event, procs| {
        if let Event::Signal(910_100, _) = event
            && !forked
        {
            forked = true;
            fork(procs, 910_100, 910_101, 2);
        }
    });
    assert_eq!(
        phase(&kill_request(&daemon, "proc-fs", 1).await),
        v1::ReceiptPhase::Accepted
    );
    let key = "kill:proc-fs:910100:procfs:1";

    assert_eq!(drain(&daemon, &table, false).await.retries_pending, 1);
    assert_eq!(table.killed(), vec![910_100, 910_101]);
    assert_eq!(ledger(&daemon, key), Some(("claimed".into(), None)));
    drain(&daemon, &table, true).await;
    assert_eq!(
        ledger(&daemon, key),
        Some(("settled".into(), Some("quiescent".into())))
    );
    assert!(table.alive().is_empty());
    shutdown(daemon);
}

#[tokio::test]
async fn a_scan_never_takes_an_anchor_from_a_replacement_generation() {
    let dir = TestDir::new("freeze-generation");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-gen",
        "agent-rev-a",
        911_000,
        1,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    table.spawn(911_000, 1, 911_000);
    table.spawn(911_001, 2, 911_000);
    table.stubborn.lock().unwrap().push(911_001);
    drain(&daemon, &table, false).await;
    assert_eq!(table.killed(), vec![911_000], "the member survived SIGKILL");

    // Mid-scan, right after reading the rostered member, it dies and a replacement generation's process
    // (its own leader already gone) appears in the reused PGID.
    let mut replaced = false;
    table.script(move |event, procs| {
        if event
            == (Event::Scanned {
                pgid: 911_000,
                pid: 911_001,
            })
            && !replaced
        {
            replaced = true;
            procs.remove(&911_001);
            procs.insert(911_002, Entry::new(9, 911_000));
        }
    });
    drain(&daemon, &table, true).await;
    drain(&daemon, &table, true).await;
    assert!(table.refused.lock().unwrap().is_empty());
    assert_eq!(
        table.killed(),
        vec![911_000],
        "the replacement is never signalled"
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("parked")));
    assert_eq!(
        roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}")),
        vec![(911_000, "Orphaned".into()), (911_001, "Orphaned".into())]
    );
    shutdown(daemon);
}

#[tokio::test]
async fn a_remote_or_foreign_group_identity_never_suppresses_a_local_member() {
    let dir = TestDir::new("identity-env-pgid");
    let daemon = open_seeded(&dir, clock());
    register(
        &daemon,
        "proc-local",
        "agent-rev-a",
        912_000,
        1,
        ids::ENV_LOCAL,
    )
    .await;
    // A remote process that happens to share the local child's pid and start tick.
    register(
        &daemon,
        "proc-remote",
        "agent-rev-a",
        912_001,
        7,
        "env-studio",
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    table.spawn(912_000, 1, 912_000);
    table.spawn(912_001, 7, 912_000);

    drain(&daemon, &table, false).await;
    assert_eq!(table.killed(), vec![912_000, 912_001]);
    drain(&daemon, &table, true).await;
    let mut phases = roster(&daemon, &format!("lease_revocation:{lease_id}:{fence}"));
    phases.sort();
    assert_eq!(
        phases,
        vec![
            (912_000, "Quiescent".into()),
            (912_001, "Bound".into()),
            (912_001, "Quiescent".into()),
        ],
        "the local child is its own identity beside the remote one"
    );
    assert!(revoking(
        &lease(&daemon, &lease_id).expect("remote awaits the Owner")
    ));
    shutdown(daemon);
}

#[tokio::test]
async fn a_legacy_member_kill_signals_exactly_its_target_within_its_fence() {
    let dir = TestDir::new("legacy-member-kill");
    let daemon = open_seeded(&dir, clock());
    let (lease_id, fence) = forced_rig(&daemon, "agent-rev-a").await;
    let table = Table::default();
    // The member now leads its own group with a peer; a second member's fence has moved on.
    table.spawn(913_000, 3, 913_000);
    table.spawn(913_001, 4, 913_000);
    table.spawn(913_100, 5, 913_100);
    let member = |pid: u32, start: u64, at: u64| {
        let body = serde_json::json!({
            "pid": pid, "start_identity": format!("procfs:{start}"),
            "origin": { "Revocation": { "lease_id": lease_id, "fence": at, "attempt": 0 } },
        });
        serde_json::to_vec(&body).expect("encode")
    };
    let live = format!("kill:proc-m:913000:procfs:3@{lease_id}:{fence}:0");
    let stale = format!("kill:proc-s:913100:procfs:5@{lease_id}:{}:0", fence - 1);
    insert_intent(
        &daemon,
        &live,
        "kill_process",
        ("processes", "proc-m"),
        &member(913_000, 3, fence),
    );
    insert_intent(
        &daemon,
        &stale,
        "kill_process",
        ("processes", "proc-s"),
        &member(913_100, 5, fence - 1),
    );

    drain(&daemon, &table, false).await;
    drain(&daemon, &table, true).await;
    assert_eq!(
        table.killed(),
        vec![913_000],
        "never the target's new group"
    );
    assert_eq!(table.alive(), vec![913_001, 913_100]);
    assert_eq!(
        ledger(&daemon, &live),
        Some(("settled".into(), Some("quiescent".into())))
    );
    assert_eq!(
        ledger(&daemon, &stale),
        Some(("settled".into(), Some("superseded".into())))
    );
    shutdown(daemon);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lane_reassigned_mid_attempt_is_re_observed_under_the_new_owner() {
    let dir = TestDir::new("lease-owner-mid-attempt");
    let daemon = open_seeded(&dir, clock());
    daemon
        .plan_add_node(
            ids::MISSION_LIVE,
            "atlas-app",
            v1::PlanNode {
                id: "lane-mid".into(),
                kind: Some(v1::PlanNodeKind::Lane as i32),
                owner: "agent-rev-owner-a".into(),
                ..Default::default()
            },
        )
        .await
        .expect("add lane");
    register(
        &daemon,
        "proc-mid",
        "agent-rev-owner-a",
        914_000,
        1,
        ids::ENV_LOCAL,
    )
    .await;
    let (lease_id, fence) = forced_rig(&daemon, "lane-mid").await;
    let table = Arc::new(Table::default());
    let (paused_tx, paused_rx) = std::sync::mpsc::channel::<()>();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
    let mut paused = false;
    table.script(move |event, _| {
        if event == Event::Inspect(914_000) && !paused {
            paused = true;
            paused_tx.send(()).expect("paused");
            resume_rx.recv().expect("resume");
        }
    });
    let worker = {
        let (daemon, table) = (daemon.clone(), table.clone());
        tokio::spawn(async move {
            drain_process_effects(&daemon, table.as_ref(), table.as_ref(), true).await
        })
    };
    tokio::task::spawn_blocking(move || paused_rx.recv())
        .await
        .expect("join")
        .expect("attempt paused mid-observation");
    let edit = daemon
        .submit(
            &owner(),
            v1::EditNodeRequest {
                meta: meta(node("lane-mid"), node_revision(&daemon, "lane-mid")),
                patch_ref: Some(v1::Ref {
                    kind: "owner".into(),
                    id: "agent-rev-owner-b".into(),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("edit owner");
    assert_accepted(&edit);
    resume_tx.send(()).expect("resume");
    let report = worker.await.expect("join").expect("drain");
    assert_eq!(
        report.retries_pending, 1,
        "observed under owner a: never stamped b"
    );
    assert!(revoking(&lease(&daemon, &lease_id).expect("not settled")));
    let key = format!("lease_revocation:{lease_id}:{fence}");
    let body: Vec<u8> = ledger_conn(&daemon)
        .query_row(
            "SELECT payload FROM outbox WHERE intent_key = ?1",
            [&key],
            |row| row.get(0),
        )
        .expect("intent");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("payload");
    assert_eq!(payload["holder_owner"], "agent-rev-owner-b");

    drain(&daemon, &table, true).await;
    assert!(
        lease(&daemon, &lease_id).is_none(),
        "re-observed under b, then settled"
    );
    assert_promoted(&daemon);
    shutdown(daemon);
}

#[tokio::test]
async fn a_stream_of_notifications_never_delays_a_due_retry() {
    let dir = TestDir::new("lease-retry-deadline");
    let daemon = open_seeded(&dir, clock());
    register(&daemon, "proc-u", "agent-rev-a", 915_000, 5, ids::ENV_LOCAL).await;
    for i in 0..60u32 {
        register(
            &daemon,
            &format!("proc-noise-{i}"),
            "agent-rev-z",
            915_100 + i,
            u64::from(i),
            ids::ENV_LOCAL,
        )
        .await;
    }
    let (first_tx, mut first_rx) = tokio::sync::mpsc::unbounded_channel();
    let table = Arc::new(Table::default());
    table.spawn(915_000, 5, 915_000);
    table.mark_unknown(915_000);
    // Attempt 0 cannot prove anything; the process is gone by the time its retry runs.
    table.script(move |event, procs| {
        if event == Event::Signal(915_000, ProcessSignal::Kill) && procs.remove(&915_000).is_some()
        {
            let _ = first_tx.send(());
        }
    });
    let (lease_id, _) = forced_rig(&daemon, "agent-rev-a").await;
    let worker = spawn_process_effects_worker(daemon.clone(), table.clone(), table.clone());
    tokio::time::timeout(Duration::from_secs(10), first_rx.recv())
        .await
        .expect("attempt 0 ran");

    let started = std::time::Instant::now();
    for i in 0..60u32 {
        if lease(&daemon, &lease_id).is_none() {
            break;
        }
        let noise = kill_request(&daemon, &format!("proc-noise-{i}"), u64::from(i)).await;
        assert_eq!(phase(&noise), v1::ReceiptPhase::Accepted);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        lease(&daemon, &lease_id).is_none(),
        "the due retry ran despite a notification every 50ms ({:?})",
        started.elapsed()
    );
    assert_promoted(&daemon);
    daemon.shutdown();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker exits on shutdown")
        .expect("worker join");
}
