//! Process-effects worker: sole consumer of `lease_revocation` and `kill_process`, woken by `process_effects_notify`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tonic::Status;

use super::{
    Liveness, ProcessHost, ProcfsHost, SignalOutcome, drop_lease, fenced_lease, holder_processes,
    is_revoking,
};
use crate::daemon::AkortDaemon;
use crate::error::{GuardrailEvent, GuardrailKind, Rejection, issue};
use crate::state::ref_id;
use crate::storage::Tx;

pub const KIND_LEASE_REVOCATION: &str = "lease_revocation";
pub const KIND_KILL_PROCESS: &str = "kill_process";

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_CAP: Duration = Duration::from_secs(30);

pub fn is_process_effect_kind(kind: &str) -> bool {
    matches!(kind, KIND_LEASE_REVOCATION | KIND_KILL_PROCESS)
}

/// One lease-bound process identity, captured from `processes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundProcess {
    pub process_ref: String,
    pub environment_id: String,
    pub pid: u32,
    pub start_identity: String,
    /// Group members verified in an earlier observation: the continuity set for this leader's PGID.
    #[serde(default)]
    pub known_members: Vec<(u32, String)>,
}

impl From<&v1::OwnedProcess> for BoundProcess {
    fn from(process: &v1::OwnedProcess) -> Self {
        Self {
            process_ref: ref_id(&process.r#ref),
            environment_id: process.environment_id.clone(),
            pid: process.pid,
            start_identity: process.start_identity.clone(),
            known_members: Vec::new(),
        }
    }
}

/// Every process bound to the holder when the lease was forced REVOKING (re-read on each attempt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationPayload {
    pub lease_id: String,
    pub fence: u64,
    pub attempt: u32,
    pub holder_id: String,
    pub processes: Vec<BoundProcess>,
}

impl RevocationPayload {
    pub fn intent_key(&self) -> String {
        let base = revocation_key(&self.lease_id, self.fence);
        match self.attempt {
            0 => base,
            attempt => format!("{base}:{attempt}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KillOrigin {
    /// `KillProcess`; a transient failure re-enqueues the next attempt.
    Request { attempt: u32 },
    /// A revocation attempt; its own next attempt re-assesses and re-kills.
    Revocation {
        lease_id: String,
        fence: u64,
        attempt: u32,
    },
}

/// Kill exactly `(pid, start_identity)`: a registered process or a verified member of its group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillPayload {
    pub pid: u32,
    pub start_identity: String,
    pub origin: KillOrigin,
}

impl KillPayload {
    fn is_retry(&self) -> bool {
        matches!(self.origin, KillOrigin::Request { attempt } if attempt > 0)
    }
}

fn revocation_key(lease_id: &str, fence: u64) -> String {
    format!("{KIND_LEASE_REVOCATION}:{lease_id}:{fence}")
}

fn is_revocation_key_of(key: &str, base: &str) -> bool {
    key == base
        || key
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with(':'))
}

pub fn kill_key(process_id: &str, payload: &KillPayload) -> String {
    let identity = &payload.start_identity;
    match &payload.origin {
        KillOrigin::Request { attempt: 0 } => format!("kill:{process_id}:{identity}"),
        KillOrigin::Request { attempt } => format!("kill:{process_id}:{identity}#{attempt}"),
        KillOrigin::Revocation {
            lease_id,
            fence,
            attempt,
        } => format!("kill:{process_id}:{identity}@{lease_id}:{fence}:{attempt}"),
    }
}

pub(crate) fn enqueue_revocation(tx: &mut Tx, payload: RevocationPayload) {
    let body = serde_json::to_vec(&payload).unwrap_or_default();
    tx.enqueue(
        payload.intent_key(),
        KIND_LEASE_REVOCATION,
        ("leases", &payload.lease_id),
        body,
    );
}

pub(crate) fn enqueue_kill(tx: &mut Tx, process_id: &str, payload: KillPayload) {
    let body = serde_json::to_vec(&payload).unwrap_or_default();
    tx.enqueue(
        kill_key(process_id, &payload),
        KIND_KILL_PROCESS,
        ("processes", process_id),
        body,
    );
}

/// Signals exactly `(pid, start_identity)` or nothing; implementations must never signal by bare pid or PGID.
pub trait ProcessSignaler: Send + Sync {
    fn kill(&self, pid: u32, start_identity: &str) -> SignalOutcome;
}

/// SIGKILL through `process::signal_verified` (pidfd-bound identity).
#[derive(Debug, Default, Clone, Copy)]
pub struct PidfdKill;

impl ProcessSignaler for PidfdKill {
    #[cfg(unix)]
    fn kill(&self, pid: u32, start_identity: &str) -> SignalOutcome {
        super::signal_verified(pid, start_identity, rustix::process::Signal::KILL)
    }

    #[cfg(not(unix))]
    fn kill(&self, _pid: u32, _start_identity: &str) -> SignalOutcome {
        SignalOutcome::Failed("identity-bound signalling needs Linux pidfds".to_owned())
    }
}

/// What one lease-bound process (and its surviving group) needs before the lease may move.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Quiescence {
    Quiescent,
    /// Live identities to kill: the leader and/or group members proven continuous with it.
    Busy(Vec<(u32, String)>),
    Unknown,
    /// Group members whose continuity with the leader cannot be proven; never signalled, left to the operator.
    Orphaned,
}

/// Assesses one bound process and returns it with its continuity set extended by this observation.
fn assess(host: &dyn ProcessHost, mut process: BoundProcess) -> (BoundProcess, Quiescence) {
    let members = host.group_members(process.pid);
    let leader = host.inspect(process.pid, &process.start_identity);
    let alive = match leader {
        Liveness::Unknown => return (process, Quiescence::Unknown),
        // A PGID number is never reallocated while any member lives, so a reused pid means the group emptied.
        Liveness::Reused => return (process, Quiescence::Quiescent),
        Liveness::Alive => true,
        Liveness::Exited => false,
    };
    let leader_target = (process.pid, process.start_identity.clone());
    let Some(members) = members else {
        let quiescence = if alive {
            Quiescence::Busy(vec![leader_target])
        } else {
            Quiescence::Unknown
        };
        return (process, quiescence);
    };
    let others: Vec<(u32, String)> = members
        .into_iter()
        .filter(|(pid, _)| *pid != process.pid)
        .collect();
    // A PGID is reused only after its group empties, so a snapshot (taken before the leader check) that
    // holds the verified-alive leader or an already-known member proves these members are the same group;
    // without such an anchor the group may have emptied and been reused, so nothing new is trusted.
    let continuous = alive
        || others
            .iter()
            .any(|member| process.known_members.contains(member));
    if !continuous {
        let quiescence = if others.is_empty() {
            Quiescence::Quiescent
        } else {
            Quiescence::Orphaned
        };
        return (process, quiescence);
    }
    for member in &others {
        if !process.known_members.contains(member) {
            process.known_members.push(member.clone());
        }
    }
    let mut targets = others;
    if alive {
        targets.insert(0, leader_target);
    }
    let quiescence = if targets.is_empty() {
        Quiescence::Quiescent
    } else {
        Quiescence::Busy(targets)
    };
    (process, quiescence)
}

/// Starts the process-effects worker; it exits on daemon shutdown.
pub fn spawn_revocation_worker(daemon: Arc<AkortDaemon>) -> tokio::task::JoinHandle<()> {
    spawn_process_effects_worker(daemon, Arc::new(ProcfsHost), Arc::new(PidfdKill))
}

/// `spawn_revocation_worker` over an injected process host and signaler.
pub fn spawn_process_effects_worker(
    daemon: Arc<AkortDaemon>,
    host: Arc<dyn ProcessHost>,
    signaler: Arc<dyn ProcessSignaler>,
) -> tokio::task::JoinHandle<()> {
    let mut shutdown = daemon.shutdown_tx.subscribe();
    tokio::spawn(async move {
        let notify = daemon.process_effects_notify().clone();
        let mut include_retries = true;
        let mut backoff: Option<Duration> = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let drained =
                drain_process_effects(&daemon, host.as_ref(), signaler.as_ref(), include_retries)
                    .await;
            let retry = match drained {
                Ok(report) => report.retries_pending > 0,
                Err(status) => {
                    if *shutdown.borrow() {
                        break;
                    }
                    tracing::warn!(%status, "process-effects drain failed; retrying");
                    true
                }
            };
            backoff = retry.then(|| backoff.map_or(RETRY_BASE, |delay| (delay * 2).min(RETRY_CAP)));
            include_retries = false;
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = &mut notified => {}
                _ = tokio::time::sleep(backoff.unwrap_or_default()), if backoff.is_some() => {
                    include_retries = true;
                }
            }
        }
    })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrainReport {
    pub processed: usize,
    /// Retry attempts (revocation or kill) left pending for the backoff timer.
    pub retries_pending: usize,
}

struct PendingEffect {
    key: String,
    kind: String,
    target_id: String,
    payload: Vec<u8>,
}

/// One pass over pending process effects; `include_retries` also runs retry attempts.
pub async fn drain_process_effects(
    daemon: &AkortDaemon,
    host: &dyn ProcessHost,
    signaler: &dyn ProcessSignaler,
    include_retries: bool,
) -> Result<DrainReport, Status> {
    let pending = daemon
        .query_ledger(|sql| {
            let mut stmt = sql.prepare(
                "SELECT intent_key, kind, target_id, payload FROM outbox
                 WHERE kind IN (?1, ?2) AND state IN ('pending', 'claimed')
                 ORDER BY created_cursor, intent_key",
            )?;
            let rows = stmt
                .query_map(params![KIND_LEASE_REVOCATION, KIND_KILL_PROCESS], |row| {
                    Ok(PendingEffect {
                        key: row.get(0)?,
                        kind: row.get(1)?,
                        target_id: row.get(2)?,
                        payload: row.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    let mut report = DrainReport::default();
    for effect in pending {
        let retry = if effect.kind == KIND_KILL_PROCESS {
            let Ok(payload) = serde_json::from_slice::<KillPayload>(&effect.payload) else {
                settle(
                    daemon,
                    &effect.key,
                    "processes",
                    &effect.target_id,
                    "undecodable",
                )
                .await?;
                continue;
            };
            if payload.is_retry() && !include_retries {
                report.retries_pending += 1;
                continue;
            }
            run_kill(daemon, signaler, &effect, payload).await?
        } else {
            let Ok(payload) = serde_json::from_slice::<RevocationPayload>(&effect.payload) else {
                settle(
                    daemon,
                    &effect.key,
                    "leases",
                    &effect.target_id,
                    "undecodable",
                )
                .await?;
                continue;
            };
            if payload.attempt > 0 && !include_retries {
                report.retries_pending += 1;
                continue;
            }
            run_revocation(daemon, host, &effect, payload).await?
        };
        report.processed += 1;
        if retry {
            report.retries_pending += 1;
        }
    }
    Ok(report)
}

/// Claims the intent and its `effect_ledger` row; `None` if it was settled meanwhile. A crashed claim is reclaimed.
fn claim(
    tx: &mut Tx,
    key: &str,
    target_kind: &str,
    target_id: &str,
) -> Result<Option<u64>, Rejection> {
    let generation: Option<i64> = tx
        .sql
        .query_row(
            "SELECT claim_generation FROM outbox WHERE intent_key = ?1 AND state IN ('pending', 'claimed')",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let Some(generation) = generation else {
        return Ok(None);
    };
    let next = generation.max(0) + 1;
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'claimed', claim_generation = ?2 WHERE intent_key = ?1",
            params![key, next],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    tx.sql
        .execute(
            "INSERT INTO effect_ledger (effect_key, mission_id, target_kind, target_id, claim_generation, state, claimed_cursor)
             VALUES (?1, '', ?2, ?3, ?4, 'claimed', ?5)
             ON CONFLICT (effect_key) DO UPDATE SET claim_generation = excluded.claim_generation, state = 'claimed'",
            params![key, target_kind, target_id, next, tx.next_cursor as i64],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(Some(next as u64))
}

fn observe(tx: &mut Tx, key: &str, observation: &str, outcome: &str) -> Result<(), Rejection> {
    tx.sql
        .execute(
            "INSERT OR IGNORE INTO effect_observations (effect_key, observation_id, outcome, archived, conflicting, observed_cursor)
             VALUES (?1, ?2, ?3, 0, 0, ?4)",
            params![key, observation, outcome, tx.next_cursor as i64],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(())
}

/// Settles the ledger row with its observation (the durable ack) and retires the outbox intent.
fn settle_effect(
    tx: &mut Tx,
    key: &str,
    target_kind: &str,
    target_id: &str,
    outcome: &str,
) -> Result<(), Rejection> {
    let cursor = tx.next_cursor as i64;
    let observation = format!("{outcome}@{cursor}");
    tx.sql
        .execute(
            "INSERT INTO effect_ledger (effect_key, mission_id, target_kind, target_id, claim_generation, state, outcome, settled_observation_id, claimed_cursor, settled_cursor)
             VALUES (?1, '', ?2, ?3, 1, 'settled', ?4, ?5, ?6, ?6)
             ON CONFLICT (effect_key) DO UPDATE SET state = 'settled', outcome = excluded.outcome,
               settled_observation_id = excluded.settled_observation_id, settled_cursor = excluded.settled_cursor
             WHERE effect_ledger.state = 'claimed'",
            params![key, target_kind, target_id, outcome, observation, cursor],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    observe(tx, key, &observation, outcome)?;
    retire(tx, key)
}

fn retire(tx: &mut Tx, key: &str) -> Result<(), Rejection> {
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
            params![key],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(())
}

async fn host_tx<R: Send + 'static>(
    daemon: &AkortDaemon,
    decide: impl FnOnce(&mut Tx) -> Result<R, Rejection> + Send + 'static,
) -> Result<R, Status> {
    daemon
        .host(decide)
        .await?
        .map_err(|rejection| Status::internal(format!("{:?}", rejection.issue())))
}

async fn claim_effect(
    daemon: &AkortDaemon,
    key: &str,
    target_kind: &'static str,
    target_id: &str,
) -> Result<bool, Status> {
    let (key, target) = (key.to_owned(), target_id.to_owned());
    Ok(
        host_tx(daemon, move |tx| claim(tx, &key, target_kind, &target))
            .await?
            .is_some(),
    )
}

async fn settle(
    daemon: &AkortDaemon,
    key: &str,
    target_kind: &'static str,
    target_id: &str,
    outcome: &'static str,
) -> Result<(), Status> {
    let (key, target) = (key.to_owned(), target_id.to_owned());
    host_tx(daemon, move |tx| {
        settle_effect(tx, &key, target_kind, &target, outcome)
    })
    .await
}

/// Acks the actual signal result; a failed `KillProcess` request re-enqueues its next attempt.
async fn run_kill(
    daemon: &AkortDaemon,
    signaler: &dyn ProcessSignaler,
    effect: &PendingEffect,
    payload: KillPayload,
) -> Result<bool, Status> {
    if !claim_effect(daemon, &effect.key, "processes", &effect.target_id).await? {
        return Ok(false);
    }
    let outcome = signaler.kill(payload.pid, &payload.start_identity);
    let (key, process_id) = (effect.key.clone(), effect.target_id.clone());
    host_tx(daemon, move |tx| {
        let label = match &outcome {
            SignalOutcome::Signaled => "signaled",
            SignalOutcome::NotRunning => "not_running",
            SignalOutcome::Failed(_) => "failed",
        };
        settle_effect(tx, &key, "processes", &process_id, label)?;
        match (outcome, payload.origin) {
            (SignalOutcome::Failed(_), KillOrigin::Request { attempt }) => {
                enqueue_kill(
                    tx,
                    &process_id,
                    KillPayload {
                        origin: KillOrigin::Request {
                            attempt: attempt + 1,
                        },
                        ..payload
                    },
                );
                Ok(true)
            }
            _ => Ok(false),
        }
    })
    .await
}

/// Proves every lease-bound process quiescent or schedules the next step; `true` when a retry was enqueued.
async fn run_revocation(
    daemon: &AkortDaemon,
    host: &dyn ProcessHost,
    effect: &PendingEffect,
    payload: RevocationPayload,
) -> Result<bool, Status> {
    if !claim_effect(daemon, &effect.key, "leases", &payload.lease_id).await? {
        return Ok(false);
    }
    let env = daemon.environment_id().to_owned();
    let mut bound: BTreeMap<String, BoundProcess> = payload
        .processes
        .iter()
        .map(|process| (process.process_ref.clone(), process.clone()))
        .collect();
    let current = daemon.read(|state| holder_processes(state, &payload.holder_id));
    for process in &current {
        let process = BoundProcess::from(process);
        bound.entry(process.process_ref.clone()).or_insert(process);
    }
    let (local, remote): (Vec<BoundProcess>, Vec<BoundProcess>) = bound
        .into_values()
        .partition(|process| process.environment_id == env);
    let assessed: Vec<(BoundProcess, Quiescence)> = local
        .into_iter()
        .map(|process| assess(host, process))
        .collect();
    let key = effect.key.clone();
    host_tx(daemon, move |tx| {
        let still_revoking = tx
            .get::<v1::Lease>(&payload.lease_id)
            .is_some_and(|lease| lease.fence == payload.fence && is_revoking(lease));
        if !still_revoking {
            settle_effect(tx, &key, "leases", &payload.lease_id, "superseded")?;
            return Ok(false);
        }
        let mut unknown = false;
        let mut busy = false;
        let mut orphaned = false;
        for (process, quiescence) in &assessed {
            match quiescence {
                Quiescence::Quiescent => observe(
                    tx,
                    &key,
                    &quiescent_observation(&process.process_ref, &process.start_identity),
                    "quiescent",
                )?,
                Quiescence::Unknown => unknown = true,
                Quiescence::Orphaned => {
                    orphaned = true;
                    let observation = orphaned_observation(process.pid);
                    observe(tx, &key, &observation, "orphaned")?;
                    let lease = tx.get::<v1::Lease>(&payload.lease_id);
                    let node = lease.map(|l| l.plan_node_id.clone()).unwrap_or_default();
                    let mission_id = tx
                        .internal_ref()
                        .nodes
                        .get(&node)
                        .map(|meta| meta.mission_id.clone())
                        .unwrap_or_default();
                    crate::telemetry::record_guardrail(
                        tx,
                        &GuardrailEvent {
                            kind: GuardrailKind::ExclusiveResourceQueued,
                            mission_id,
                            plan_node_id: (!node.is_empty()).then_some(node),
                            detail: Some(observation),
                        },
                    )?;
                }
                Quiescence::Busy(targets) => {
                    busy = true;
                    for (pid, identity) in targets {
                        enqueue_kill(
                            tx,
                            &process.process_ref,
                            KillPayload {
                                pid: *pid,
                                start_identity: identity.clone(),
                                origin: KillOrigin::Revocation {
                                    lease_id: payload.lease_id.clone(),
                                    fence: payload.fence,
                                    attempt: payload.attempt,
                                },
                            },
                        );
                    }
                }
            }
        }
        if busy || unknown {
            let outcome = if busy { "busy" } else { "unknown" };
            settle_effect(tx, &key, "leases", &payload.lease_id, outcome)?;
            enqueue_revocation(
                tx,
                RevocationPayload {
                    attempt: payload.attempt + 1,
                    processes: assessed
                        .into_iter()
                        .map(|(process, _)| process)
                        .chain(remote)
                        .collect(),
                    ..payload
                },
            );
            return Ok(true);
        }
        if orphaned || assessed.is_empty() || !remote.is_empty() {
            // Nothing local left to prove: the claimed ledger row awaits ForceRelease{confirm_quiesced}.
            retire(tx, &key)?;
            return Ok(false);
        }
        settle_revocation(tx, &payload.lease_id, payload.fence)?;
        settle_effect(tx, &key, "leases", &payload.lease_id, "quiescent")?;
        Ok(false)
    })
    .await
}

fn quiescent_observation(process_ref: &str, start_identity: &str) -> String {
    format!("quiescent:{process_ref}:{start_identity}")
}

fn orphaned_observation(pgid: u32) -> String {
    format!("orphaned:{pgid}")
}

/// Removes a REVOKING lease at `fence` and promotes waiters with their phase and plan node.
pub fn settle_revocation(tx: &mut Tx, lease_id: &str, fence: u64) -> Result<(), Rejection> {
    let lease = fenced_lease(tx, lease_id, fence)?;
    if !is_revoking(&lease) {
        return Err(issue(IssueCode::GateBlocked));
    }
    drop_lease(tx, &lease);
    Ok(())
}

/// Owner attestation (D-11): each current local registration is quiescent or orphaned by the latest attempt.
pub(crate) fn confirm_quiesced(
    tx: &mut Tx,
    lease: &v1::Lease,
) -> Result<Option<String>, Rejection> {
    if !is_revoking(lease) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let lease_id = ref_id(&lease.r#ref);
    let base = revocation_key(&lease_id, lease.fence);
    let keys: Vec<(String, String)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT effect_key, state FROM effect_ledger WHERE target_kind = 'leases' AND target_id = ?1
                 ORDER BY claimed_cursor, effect_key",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        stmt.query_map(params![lease_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .and_then(Iterator::collect)
            .map_err(|_| issue(IssueCode::Unsupported))?
    };
    let keys: Vec<(String, String)> = keys
        .into_iter()
        .filter(|(key, _)| is_revocation_key_of(key, &base))
        .collect();
    let local: Vec<v1::OwnedProcess> = holder_processes(tx.state(), &lease.holder_id)
        .into_iter()
        .filter(|process| process.environment_id == tx.env)
        .collect();
    let observed = |key: &str, observation: &str| {
        tx.sql
            .query_row(
                "SELECT 1 FROM effect_observations WHERE effect_key = ?1 AND observation_id = ?2",
                params![key, observation],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    };
    let latest = keys.last().map(|(key, _)| key.as_str());
    let mut orphan = None;
    for process in &local {
        let quiescent = quiescent_observation(&ref_id(&process.r#ref), &process.start_identity);
        if keys.iter().any(|(key, _)| observed(key, &quiescent)) {
            continue;
        }
        let orphaned = orphaned_observation(process.pid);
        if latest.is_some_and(|key| observed(key, &orphaned)) {
            orphan = Some(orphaned);
            continue;
        }
        return Err(issue(IssueCode::GateBlocked));
    }
    settle_revocation(tx, &lease_id, lease.fence)?;
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'done' WHERE kind = ?1 AND target_id = ?2 AND state != 'done'",
            params![KIND_LEASE_REVOCATION, lease_id],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let base_recorded = keys.iter().any(|(key, _)| key == &base);
    let open: Vec<String> = keys
        .into_iter()
        .filter(|(_, state)| state == "claimed")
        .map(|(key, _)| key)
        .collect();
    if open.is_empty() {
        let ack = if base_recorded {
            format!("{base}:operator")
        } else {
            base
        };
        settle_effect(tx, &ack, "leases", &lease_id, "operator_quiesced")?;
        return Ok(orphan);
    }
    for key in open {
        settle_effect(tx, &key, "leases", &lease_id, "operator_quiesced")?;
    }
    Ok(orphan)
}
