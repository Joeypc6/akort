//! Process-effects worker: sole consumer of `lease_revocation` and `kill_process`, woken by `process_effects_notify`.
//! Every intent carries a roster of full identities (env, ref, pid, start identity, pgid), each moving `Bound →
//! Signaling(n) → Signaled(n) → Quiescent(n) | Orphaned(n) | Unknown(n)`; a lease fence and a direct kill run the same
//! step: freeze each group to a fixpoint, SIGKILL the frozen set, re-check on the next attempt. Write-ahead: every
//! identity is committed as `Signaling` to the claimed intent before it receives any signal, so a reclaim resumes from
//! it. Identities never leave a roster; settle and Owner confirm both read the one pure `verdict`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tonic::Status;

use super::{
    Liveness, ProcessHost, ProcfsHost, SignalOutcome, drop_lease, fenced_lease, holder_owner,
    holder_processes, is_revoking,
};
use crate::daemon::AkortDaemon;
use crate::error::{GuardrailEvent, GuardrailKind, Rejection, issue};
use crate::state::ref_id;
use crate::storage::Tx;

pub const KIND_LEASE_REVOCATION: &str = "lease_revocation";
pub const KIND_KILL_PROCESS: &str = "kill_process";

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_CAP: Duration = Duration::from_secs(30);
/// Scan → freeze rounds per group and attempt; hitting it leaves the group Unknown, never released.
pub const MAX_FREEZE_ROUNDS: usize = 8;
/// Full `/proc` scans per drain pass; intents past it wait for the next pass.
pub const SCANS_PER_DRAIN: usize = 64;
/// Identities one roster may hold; a group that would grow past it stays Unknown.
pub const MAX_ROSTER: usize = 1024;

pub fn is_process_effect_kind(kind: &str) -> bool {
    matches!(kind, KIND_LEASE_REVOCATION | KIND_KILL_PROCESS)
}

/// One process a roster must quiesce; every field is part of its proof key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub process_ref: String,
    pub environment_id: String,
    pub pid: u32,
    pub start_identity: String,
    /// Its own pid for a registered process; the leader's for a group member found by enumeration.
    pub pgid: u32,
}

impl Identity {
    fn registered(process: &v1::OwnedProcess) -> Self {
        Self {
            process_ref: ref_id(&process.r#ref),
            environment_id: process.environment_id.clone(),
            pid: process.pid,
            start_identity: process.start_identity.clone(),
            pgid: process.pid,
        }
    }

    fn target(&self) -> (u32, String) {
        (self.pid, self.start_identity.clone())
    }

    fn is_leader(&self) -> bool {
        self.pid == self.pgid
    }

    fn observation(&self, outcome: &str) -> String {
        format!(
            "{outcome}:{}:{}:{}",
            self.process_ref, self.pid, self.start_identity
        )
    }
}

/// Per-identity state; the number is the attempt that recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Bound,
    /// Written ahead of its first signal (SIGSTOP, then SIGKILL); a reclaim finds it and signals again.
    Signaling(u64),
    /// SIGKILL was delivered or found it gone; the next attempt re-checks the group.
    Signaled(u64),
    Quiescent(u64),
    /// Gone, but its PGID holds processes not provably its own: never signalled, the Owner attests.
    Orphaned(u64),
    Unknown(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub identity: Identity,
    pub phase: Phase,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Roster(pub Vec<Member>);

impl Roster {
    /// Adds `identity` as `Bound` unless the roster already holds exactly it.
    fn bind(&mut self, identity: Identity) {
        if !self.0.iter().any(|member| member.identity == identity) {
            self.0.push(Member {
                identity,
                phase: Phase::Bound,
            });
        }
    }

    fn bind_registered(&mut self, processes: &[v1::OwnedProcess]) {
        for process in processes {
            self.bind(Identity::registered(process));
        }
    }

    fn local<'a>(&'a self, env: &'a str) -> impl Iterator<Item = &'a Member> + 'a {
        self.0
            .iter()
            .filter(move |member| member.identity.environment_id == env)
    }

    fn orphan(&self, env: &str) -> Option<String> {
        self.local(env)
            .find(|member| matches!(member.phase, Phase::Orphaned(_)))
            .map(|member| member.identity.observation("orphaned"))
    }

    /// Indices of the local identities bound under `pgid`.
    fn group(&self, env: &str, pgid: u32) -> Vec<usize> {
        (0..self.0.len())
            .filter(|&i| {
                let id = &self.0[i].identity;
                id.environment_id == env && id.pgid == pgid
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A local identity is Bound, Signaling or Unknown: nothing about it is proven.
    Unproven,
    /// Every local identity was signalled or proven; a signalled one still needs its re-check.
    Signaled,
    /// The roster is non-empty, wholly local, and every identity is Quiescent.
    Quiescent,
    /// Every local identity is Quiescent or Orphaned, and an orphan, a remote identity or an empty roster is left
    /// for the Owner to attest (D-11).
    AwaitsOwner,
}

/// The one predicate: settle needs `Quiescent`; Owner confirm and a finished direct kill accept `AwaitsOwner` too.
pub fn verdict(roster: &Roster, env: &str) -> Verdict {
    let local: Vec<Phase> = roster.local(env).map(|member| member.phase).collect();
    let unproven = |phase: &Phase| {
        matches!(
            phase,
            Phase::Bound | Phase::Signaling(_) | Phase::Unknown(_)
        )
    };
    if local.iter().any(unproven) {
        return Verdict::Unproven;
    }
    if local
        .iter()
        .any(|phase| matches!(phase, Phase::Signaled(_)))
    {
        return Verdict::Signaled;
    }
    let all_quiescent = local
        .iter()
        .all(|phase| matches!(phase, Phase::Quiescent(_)));
    if !local.is_empty() && local.len() == roster.0.len() && all_quiescent {
        Verdict::Quiescent
    } else {
        Verdict::AwaitsOwner
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Revocation,
    Kill,
}

/// One intent: a lease fence, or a kill of `roster[0]` (its group, or exactly it when `exact`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    #[serde(skip)]
    pub kind: Kind,
    /// A revocation's lease; on a kill, the fence that must still be REVOKING for it to signal.
    pub lease_id: String,
    pub fence: u64,
    pub holder_id: String,
    /// Owner of the holder lane the roster was last observed under; a confirm against another owner is stale.
    pub holder_owner: String,
    pub attempt: u64,
    /// Signal exactly the roster, never its groups (a legacy revocation member kill).
    #[serde(default)]
    pub exact: bool,
    pub roster: Roster,
}

impl Fence {
    pub(crate) fn revocation(
        lease: &v1::Lease,
        lease_id: &str,
        holder_owner: String,
        processes: &[v1::OwnedProcess],
    ) -> Self {
        let mut roster = Roster::default();
        roster.bind_registered(processes);
        Self {
            lease_id: lease_id.to_owned(),
            fence: lease.fence,
            holder_id: lease.holder_id.clone(),
            holder_owner,
            roster,
            ..Self::default()
        }
    }

    pub(crate) fn kill(process: &v1::OwnedProcess) -> Self {
        let mut roster = Roster::default();
        roster.bind_registered(std::slice::from_ref(process));
        Self {
            kind: Kind::Kill,
            roster,
            ..Self::default()
        }
    }

    fn is_lease(&self) -> bool {
        self.kind == Kind::Revocation
    }

    /// Whether signalling is scoped to a lease fence that must still be REVOKING.
    fn guarded(&self) -> bool {
        !self.lease_id.is_empty()
    }

    fn target(&self) -> (&'static str, String) {
        if self.is_lease() {
            ("leases", self.lease_id.clone())
        } else {
            ("processes", self.roster.0[0].identity.process_ref.clone())
        }
    }

    pub fn intent_key(&self) -> String {
        if self.is_lease() {
            return revocation_key(&self.lease_id, self.fence);
        }
        let requested = &self.roster.0[0].identity;
        let (process_ref, pid) = (&requested.process_ref, requested.pid);
        format!("kill:{process_ref}:{pid}:{}", requested.start_identity)
    }
}

fn revocation_key(lease_id: &str, fence: u64) -> String {
    format!("{KIND_LEASE_REVOCATION}:{lease_id}:{fence}")
}

pub(crate) fn enqueue(tx: &mut Tx, fence: &Fence) {
    let kind = match fence.kind {
        Kind::Revocation => KIND_LEASE_REVOCATION,
        Kind::Kill => KIND_KILL_PROCESS,
    };
    let body = serde_json::to_vec(fence).unwrap_or_default();
    let (target_kind, target_id) = fence.target();
    tx.enqueue(fence.intent_key(), kind, (target_kind, &target_id), body);
}

/// The one decode adapter: the current roster, the two earlier JSON revocation shapes, the JSON kill payloads
/// (a member kill keeps its fence and exact scope), and the original binary kill (little-endian pid; its key
/// `kill:<ref>:<start identity>` holds the identity).
pub fn decode(kind: &str, key: &str, target_id: &str, env: &str, body: &[u8]) -> Option<Fence> {
    let identity = |process_ref: &str, environment_id: &str, pid, start: &str, pgid| Identity {
        process_ref: process_ref.to_owned(),
        environment_id: environment_id.to_owned(),
        pid,
        start_identity: start.to_owned(),
        pgid,
    };
    let fence_kind = match kind {
        KIND_LEASE_REVOCATION => Kind::Revocation,
        KIND_KILL_PROCESS => Kind::Kill,
        _ => return None,
    };
    if fence_kind == Kind::Kill
        && let Ok(bytes) = <[u8; 4]>::try_from(body)
    {
        let start = key
            .strip_prefix("kill:")?
            .strip_prefix(target_id)?
            .strip_prefix(':')?;
        if start.is_empty() {
            return None;
        }
        let pid = u32::from_le_bytes(bytes);
        let mut roster = Roster::default();
        roster.bind(identity(target_id, env, pid, start, pid));
        return Some(Fence {
            kind: Kind::Kill,
            roster,
            ..Fence::default()
        });
    }
    let wire: Wire = serde_json::from_slice(body).ok()?;
    let mut fence = Fence {
        kind: fence_kind,
        lease_id: wire.lease_id,
        fence: wire.fence,
        holder_id: wire.holder_id,
        holder_owner: wire.holder_owner,
        attempt: wire.attempt,
        exact: wire.exact,
        roster: wire.roster,
    };
    for bound in &wire.processes {
        let (env_id, pid) = (&bound.environment_id, bound.pid);
        let process_ref = &bound.process_ref;
        fence.roster.bind(identity(
            process_ref,
            env_id,
            pid,
            &bound.start_identity,
            pid,
        ));
        for (member, start) in &bound.known_members {
            fence
                .roster
                .bind(identity(process_ref, env_id, *member, start, pid));
        }
    }
    if let (Some(pid), Some(start)) = (wire.pid, wire.start_identity.as_deref()) {
        if fence_kind == Kind::Revocation {
            let process_ref = wire.holder_process_ref.as_deref().unwrap_or_default();
            let env_id = &wire.holder_environment_id;
            fence
                .roster
                .bind(identity(process_ref, env_id, pid, start, pid));
        } else {
            fence.roster.bind(identity(target_id, env, pid, start, pid));
            match wire.origin {
                Some(LegacyOrigin::Request { attempt }) => {
                    fence.attempt = attempt;
                    for (member, member_start) in &wire.known_members {
                        let member = identity(target_id, env, *member, member_start, pid);
                        fence.roster.bind(member);
                    }
                }
                Some(LegacyOrigin::Revocation {
                    lease_id,
                    fence: at,
                }) => {
                    fence.lease_id = lease_id;
                    fence.fence = at;
                    fence.exact = true;
                }
                None => {}
            }
        }
    }
    let valid = match fence_kind {
        Kind::Revocation => fence.guarded(),
        Kind::Kill => !fence.roster.0.is_empty() && (fence.guarded() || !fence.exact),
    };
    valid.then_some(fence)
}

/// Every field any payload shape ever carried; serde defaults fill what a shape lacks.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Wire {
    lease_id: String,
    fence: u64,
    holder_id: String,
    holder_owner: String,
    attempt: u64,
    exact: bool,
    roster: Roster,
    processes: Vec<LegacyBound>,
    holder_environment_id: String,
    holder_process_ref: Option<String>,
    pid: Option<u32>,
    start_identity: Option<String>,
    origin: Option<LegacyOrigin>,
    known_members: Vec<(u32, String)>,
}

#[derive(Deserialize)]
struct LegacyBound {
    process_ref: String,
    environment_id: String,
    pid: u32,
    start_identity: String,
    #[serde(default)]
    known_members: Vec<(u32, String)>,
}

#[derive(Deserialize)]
enum LegacyOrigin {
    Request { attempt: u64 },
    Revocation { lease_id: String, fence: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSignal {
    Stop,
    Kill,
    Cont,
}

/// Signals exactly `(pid, start_identity)` or nothing; implementations must never signal by bare pid or PGID.
pub trait ProcessSignaler: Send + Sync {
    fn signal(&self, pid: u32, start_identity: &str, signal: ProcessSignal) -> SignalOutcome;
}

/// Signals through `process::signal_verified` (pidfd-bound identity).
#[derive(Debug, Default, Clone, Copy)]
pub struct PidfdSignaler;

impl ProcessSignaler for PidfdSignaler {
    #[cfg(unix)]
    fn signal(&self, pid: u32, start_identity: &str, signal: ProcessSignal) -> SignalOutcome {
        use rustix::process::Signal;
        let signal = match signal {
            ProcessSignal::Stop => Signal::STOP,
            ProcessSignal::Kill => Signal::KILL,
            ProcessSignal::Cont => Signal::CONT,
        };
        super::signal_verified(pid, start_identity, signal)
    }

    #[cfg(not(unix))]
    fn signal(&self, _pid: u32, _start: &str, _signal: ProcessSignal) -> SignalOutcome {
        SignalOutcome::Failed("identity-bound signalling needs Linux pidfds".to_owned())
    }
}

/// Starts the process-effects worker; it exits on daemon shutdown.
pub fn spawn_revocation_worker(daemon: Arc<AkortDaemon>) -> tokio::task::JoinHandle<()> {
    spawn_process_effects_worker(daemon, Arc::new(ProcfsHost), Arc::new(PidfdSignaler))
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
        let mut delay: Option<Duration> = None;
        // Absolute: a notification-driven pass never pushes a due retry back.
        let mut retry_at: Option<Instant> = None;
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
            if include_retries || retry_at.is_none() {
                delay = retry.then(|| delay.map_or(RETRY_BASE, |delay| (delay * 2).min(RETRY_CAP)));
                retry_at = delay.map(|delay| Instant::now() + delay);
            }
            include_retries = false;
            let deadline = retry_at.unwrap_or_else(Instant::now);
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep_until(deadline), if retry_at.is_some() => {
                    include_retries = true;
                    retry_at = None;
                }
                _ = &mut notified => {}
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
    let env = daemon.environment_id().to_owned();
    let mut budget = SCANS_PER_DRAIN;
    let mut report = DrainReport::default();
    for effect in pending {
        let target_kind = if effect.kind == KIND_KILL_PROCESS {
            "processes"
        } else {
            "leases"
        };
        let decoded = decode(
            &effect.kind,
            &effect.key,
            &effect.target_id,
            &env,
            &effect.payload,
        );
        let Some(fence) = decoded else {
            let (key, target) = (effect.key.clone(), effect.target_id.clone());
            if claim_effect(daemon, &key, target_kind, &target).await? {
                host_tx(daemon, move |tx| {
                    settle_effect(tx, &key, target_kind, &target, "undecodable")
                })
                .await?;
            }
            continue;
        };
        if (fence.attempt > 0 && !include_retries) || budget == 0 {
            report.retries_pending += 1;
            continue;
        }
        if !claim_effect(daemon, &effect.key, target_kind, &effect.target_id).await? {
            continue;
        }
        let step = Step {
            daemon,
            host,
            signaler,
            key: effect.key,
            env: &env,
        };
        let retry = step.run(fence, &mut budget).await?;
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
    tx.sql
        .execute(
            "INSERT OR IGNORE INTO effect_observations (effect_key, observation_id, outcome, archived, conflicting, observed_cursor)
             VALUES (?1, ?2, ?3, 0, 0, ?4)",
            params![key, observation, outcome, cursor],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    set_state(tx, key, "done")
}

fn set_state(tx: &mut Tx, key: &str, state: &str) -> Result<(), Rejection> {
    tx.sql
        .execute(
            "UPDATE outbox SET state = ?2 WHERE intent_key = ?1",
            params![key, state],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(())
}

/// Rewrites the claimed intent's payload with `fence`: the durable roster a reclaim resumes from.
fn persist(tx: &mut Tx, key: &str, fence: &Fence) -> Result<(), Rejection> {
    let body = serde_json::to_vec(fence).map_err(|_| issue(IssueCode::Unsupported))?;
    tx.sql
        .execute(
            "UPDATE outbox SET payload = ?2 WHERE intent_key = ?1",
            params![key, body],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(())
}

/// Retries in place: the same row goes back to pending with the next attempt, so a fence keeps one row.
fn retry(tx: &mut Tx, key: &str, mut fence: Fence) -> Result<bool, Rejection> {
    fence.attempt += 1;
    persist(tx, key, &fence)?;
    set_state(tx, key, "pending")?;
    Ok(true)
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

fn still_revoking(tx: &Tx, fence: &Fence) -> bool {
    tx.get::<v1::Lease>(&fence.lease_id)
        .is_some_and(|lease| lease.fence == fence.fence && is_revoking(lease))
}

struct Step<'a> {
    daemon: &'a AkortDaemon,
    host: &'a dyn ProcessHost,
    signaler: &'a dyn ProcessSignaler,
    key: String,
    env: &'a str,
}

impl Step<'_> {
    /// One attempt of the machine over a claimed intent; `true` when it is pending again for a retry.
    async fn run(&self, mut fence: Fence, budget: &mut usize) -> Result<bool, Status> {
        let mut observed_owner = String::new();
        if fence.is_lease() {
            let holder = fence.holder_id.clone();
            let (current, owner) = self.daemon.read(|state| {
                (
                    holder_processes(state, &holder),
                    holder_owner(state, &holder),
                )
            });
            fence.roster.bind_registered(&current);
            observed_owner = owner;
        }
        let mut frozen = Vec::new();
        if fence.exact {
            for member in &mut fence.roster.0 {
                let id = &member.identity;
                if id.environment_id != self.env {
                    continue;
                }
                member.phase = match self.host.inspect(id.pid, &id.start_identity) {
                    Liveness::Alive => Phase::Signaling(fence.attempt),
                    Liveness::Exited | Liveness::Reused => Phase::Quiescent(fence.attempt),
                    Liveness::Unknown => Phase::Unknown(fence.attempt),
                };
            }
        } else {
            let pgids: BTreeSet<u32> = fence
                .roster
                .local(self.env)
                .map(|member| member.identity.pgid)
                .collect();
            for pgid in pgids {
                if !self.freeze(&mut fence, pgid, budget, &mut frozen).await? {
                    self.resume(&frozen);
                    return Ok(false);
                }
            }
        }
        let signaling: Vec<(u32, String)> = fence
            .roster
            .local(self.env)
            .filter(|member| matches!(member.phase, Phase::Signaling(_)))
            .map(|member| member.identity.target())
            .collect();
        if !signaling.is_empty() {
            if !self.write_ahead(&fence).await? {
                self.resume(&frozen);
                return Ok(false);
            }
            // SIGKILL ends a stopped process too, so nothing frozen is resumed on this path.
            let attempt = fence.attempt;
            for member in &mut fence.roster.0 {
                let id = &member.identity;
                if id.environment_id != self.env || !matches!(member.phase, Phase::Signaling(_)) {
                    continue;
                }
                let outcome = self
                    .signaler
                    .signal(id.pid, &id.start_identity, ProcessSignal::Kill);
                if !matches!(outcome, SignalOutcome::Failed(_)) {
                    member.phase = Phase::Signaled(attempt);
                }
            }
        }
        let (key, env) = (self.key.clone(), self.env.to_owned());
        host_tx(self.daemon, move |tx| {
            conclude(tx, &key, fence, &observed_owner, &env)
        })
        .await
    }

    /// Freezes group `pgid` to a fixpoint and records each member's phase; `false` if the fence was superseded.
    ///
    /// Convergence: each round stops (pidfd SIGSTOP) every unfrozen member the scan found. A pending stop makes
    /// `fork` restart, so a frozen process adds no members; a later scan can only find processes created before
    /// their parent froze, and the unfrozen set shrinks until a complete scan finds none. `MAX_FREEZE_ROUNDS`
    /// bounds outside joiners: hitting it leaves the group Unknown.
    async fn freeze(
        &self,
        fence: &mut Fence,
        pgid: u32,
        budget: &mut usize,
        frozen: &mut Vec<(u32, String)>,
    ) -> Result<bool, Status> {
        let attempt = fence.attempt;
        let inspect = |fence: &Fence, group: &[usize]| -> Vec<Liveness> {
            group
                .iter()
                .map(|&i| {
                    let id = &fence.roster.0[i].identity;
                    self.host.inspect(id.pid, &id.start_identity)
                })
                .collect()
        };
        for _ in 0..MAX_FREEZE_ROUNDS {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let group = fence.roster.group(self.env, pgid);
            let ids: Vec<Identity> = group
                .iter()
                .map(|&i| fence.roster.0[i].identity.clone())
                .collect();
            // Inspect, scan, inspect: an exit seen before the scan is proven by it; an anchor alive after the
            // scan proves the scan saw a single generation of this PGID.
            let pre = inspect(fence, &group);
            let scan = self.host.group_members(pgid);
            let post = inspect(fence, &group);
            let Some(scan) = scan else {
                // Not enumerable: our identities are still signalled by exact identity; nothing new is trusted.
                for (k, &i) in group.iter().enumerate() {
                    fence.roster.0[i].phase = match post[k] {
                        Liveness::Alive => Phase::Signaling(attempt),
                        Liveness::Exited | Liveness::Reused if !ids[k].is_leader() => {
                            Phase::Quiescent(attempt)
                        }
                        _ => Phase::Unknown(attempt),
                    };
                }
                return Ok(true);
            };
            let is_frozen = |id: &Identity| frozen.contains(&id.target());
            // A reused leader pid proves its PGID emptied: whatever the scan found is another generation.
            let leader_reused = ids.iter().zip(pre.iter().zip(&post)).any(|(id, (a, b))| {
                id.is_leader() && (*a == Liveness::Reused || *b == Liveness::Reused)
            });
            // Anchors: the live leader (its pid pins the PGID number) or a member this loop froze (it cannot
            // leave the group), each alive after the scan. Never a remote, foreign-pgid or unfrozen entry.
            let anchored = !leader_reused
                && ids.iter().zip(&post).any(|(id, live)| {
                    *live == Liveness::Alive
                        && (id.is_leader() || (is_frozen(id) && scan.contains(&id.target())))
                });
            let known = |entry: &(u32, String)| ids.iter().any(|id| id.target() == *entry);
            let (trusted, untrusted): (Vec<_>, Vec<_>) =
                scan.into_iter().partition(|entry| anchored || known(entry));
            let stranger = !leader_reused && !untrusted.is_empty();
            let mut targets: Vec<(u32, String)> = Vec::new();
            let alive = ids
                .iter()
                .zip(&post)
                .filter(|(_, live)| **live == Liveness::Alive)
                .map(|(id, _)| id.target());
            for target in trusted.into_iter().chain(alive) {
                if !frozen.contains(&target) && !targets.contains(&target) {
                    targets.push(target);
                }
            }
            if !targets.is_empty() {
                if fence.roster.0.len() + targets.len() > MAX_ROSTER {
                    break;
                }
                let template = ids
                    .iter()
                    .find(|id| id.is_leader())
                    .unwrap_or(&ids[0])
                    .clone();
                for (pid, start) in &targets {
                    match group
                        .iter()
                        .find(|&&i| fence.roster.0[i].identity.is(*pid, start))
                    {
                        Some(&i) => fence.roster.0[i].phase = Phase::Signaling(attempt),
                        None => fence.roster.0.push(Member {
                            identity: Identity {
                                pid: *pid,
                                start_identity: start.clone(),
                                pgid,
                                ..template.clone()
                            },
                            phase: Phase::Signaling(attempt),
                        }),
                    }
                }
                if !self.write_ahead(fence).await? {
                    return Ok(false);
                }
                let mut stuck = false;
                for (pid, start) in targets {
                    match self.signaler.signal(pid, &start, ProcessSignal::Stop) {
                        SignalOutcome::Signaled => frozen.push((pid, start)),
                        SignalOutcome::NotRunning => {}
                        SignalOutcome::Failed(_) => stuck = true,
                    }
                }
                if stuck {
                    break;
                }
                continue;
            }
            // A complete scan found nothing unfrozen. An identity that died during this round has no scan after
            // its verified exit yet, so it takes another round.
            let raced = pre
                .iter()
                .zip(&post)
                .any(|(a, b)| *a == Liveness::Alive && *b != Liveness::Alive);
            if raced {
                continue;
            }
            for (k, &i) in group.iter().enumerate() {
                fence.roster.0[i].phase = match (pre[k], post[k]) {
                    (_, Liveness::Alive) => Phase::Signaling(attempt),
                    (Liveness::Unknown, _) | (_, Liveness::Unknown) => Phase::Unknown(attempt),
                    _ if stranger => Phase::Orphaned(attempt),
                    _ => Phase::Quiescent(attempt),
                };
            }
            return Ok(true);
        }
        for &i in &fence.roster.group(self.env, pgid) {
            if !matches!(fence.roster.0[i].phase, Phase::Signaling(_)) {
                fence.roster.0[i].phase = Phase::Unknown(attempt);
            }
        }
        Ok(true)
    }

    /// Commits the roster before any signal; `false` (intent settled) if its lease fence moved on.
    async fn write_ahead(&self, fence: &Fence) -> Result<bool, Status> {
        let (ahead, key) = (fence.clone(), self.key.clone());
        host_tx(self.daemon, move |tx| {
            if ahead.guarded() && !still_revoking(tx, &ahead) {
                let (target_kind, target_id) = ahead.target();
                settle_effect(tx, &key, target_kind, &target_id, "superseded")?;
                return Ok(false);
            }
            persist(tx, &key, &ahead)?;
            Ok(true)
        })
        .await
    }

    /// A superseded attempt never leaves what it froze stopped.
    fn resume(&self, frozen: &[(u32, String)]) {
        for (pid, start) in frozen {
            self.signaler.signal(*pid, start, ProcessSignal::Cont);
        }
    }
}

impl Identity {
    fn is(&self, pid: u32, start_identity: &str) -> bool {
        self.pid == pid && self.start_identity == start_identity
    }
}

/// Records the attempt's roster and acts on its verdict.
fn conclude(
    tx: &mut Tx,
    key: &str,
    mut fence: Fence,
    observed_owner: &str,
    env: &str,
) -> Result<bool, Rejection> {
    let (target_kind, target_id) = fence.target();
    if fence.guarded() && !still_revoking(tx, &fence) {
        settle_effect(tx, key, target_kind, &target_id, "superseded")?;
        return Ok(false);
    }
    if fence.is_lease() {
        // Registrations committed since this attempt's read join unproven, so they force another attempt.
        fence
            .roster
            .bind_registered(&holder_processes(tx.state(), &fence.holder_id));
        let owner = holder_owner(tx.state(), &fence.holder_id);
        if owner != observed_owner {
            // The roster was observed under another owner: never stamp it with this one.
            fence.holder_owner = owner;
            return retry(tx, key, fence);
        }
        fence.holder_owner = owner;
    }
    match verdict(&fence.roster, env) {
        Verdict::Quiescent => {
            persist(tx, key, &fence)?;
            if fence.is_lease() {
                settle_revocation(tx, &fence.lease_id, fence.fence)?;
            }
            settle_effect(tx, key, target_kind, &target_id, "quiescent")?;
            Ok(false)
        }
        Verdict::AwaitsOwner if fence.is_lease() => {
            persist(tx, key, &fence)?;
            if let Some(observation) = fence.roster.orphan(env) {
                record_orphan(tx, &fence.lease_id, observation)?;
            }
            // The claimed ledger row awaits ForceRelease{confirm_quiesced}.
            set_state(tx, key, "done")?;
            Ok(false)
        }
        Verdict::AwaitsOwner => {
            persist(tx, key, &fence)?;
            settle_effect(tx, key, target_kind, &target_id, "orphaned")?;
            Ok(false)
        }
        Verdict::Unproven | Verdict::Signaled => retry(tx, key, fence),
    }
}

fn record_orphan(tx: &mut Tx, lease_id: &str, observation: String) -> Result<(), Rejection> {
    let node = tx
        .get::<v1::Lease>(lease_id)
        .map(|lease| lease.plan_node_id.clone())
        .unwrap_or_default();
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
    )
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

struct Attempt {
    key: String,
    live: bool,
    fence: Fence,
}

/// Every revocation row of `lease_id` at `fence`, by decoded payload; an unreadable one blocks.
fn revocation_attempts(tx: &Tx, lease_id: &str, fence: u64) -> Result<Vec<Attempt>, Rejection> {
    let rows: Vec<(String, String, Vec<u8>)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT intent_key, state, payload FROM outbox WHERE kind = ?1 AND target_id = ?2",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        stmt.query_map(params![KIND_LEASE_REVOCATION, lease_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .and_then(Iterator::collect)
        .map_err(|_| issue(IssueCode::Unsupported))?
    };
    let mut attempts = Vec::new();
    for (key, state, body) in rows {
        let decoded = decode(KIND_LEASE_REVOCATION, &key, lease_id, tx.env, &body)
            .ok_or_else(|| issue(IssueCode::GateBlocked))?;
        if decoded.lease_id == lease_id && decoded.fence == fence {
            attempts.push(Attempt {
                key,
                live: state != "done",
                fence: decoded,
            });
        }
    }
    Ok(attempts)
}

/// The highest attempt by its numeric field, never by key text or cursor (legacy fences kept one row per attempt).
fn latest(attempts: &[Attempt]) -> Option<&Attempt> {
    attempts.iter().max_by_key(|attempt| attempt.fence.attempt)
}

/// Owner attestation (D-11): the latest attempt must be bound to the current holder lane, and its roster plus every
/// current registration must pass `verdict` as `Quiescent | AwaitsOwner`.
pub(crate) fn confirm_quiesced(
    tx: &mut Tx,
    lease: &v1::Lease,
) -> Result<Option<String>, Rejection> {
    if !is_revoking(lease) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let lease_id = ref_id(&lease.r#ref);
    let attempts = revocation_attempts(tx, &lease_id, lease.fence)?;
    let latest = latest(&attempts).ok_or_else(|| issue(IssueCode::GateBlocked))?;
    let current_owner = holder_owner(tx.state(), &lease.holder_id);
    if latest.fence.holder_id != lease.holder_id || latest.fence.holder_owner != current_owner {
        return Err(issue(IssueCode::GateBlocked));
    }
    let mut roster = latest.fence.roster.clone();
    roster.bind_registered(&holder_processes(tx.state(), &lease.holder_id));
    if !matches!(
        verdict(&roster, tx.env),
        Verdict::Quiescent | Verdict::AwaitsOwner
    ) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let orphan = roster.orphan(tx.env);
    settle_revocation(tx, &lease_id, lease.fence)?;
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'done' WHERE kind = ?1 AND target_id = ?2 AND state != 'done'",
            params![KIND_LEASE_REVOCATION, lease_id],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let ledger_state = |key: &str| -> Result<Option<String>, Rejection> {
        tx.sql
            .query_row(
                "SELECT state FROM effect_ledger WHERE effect_key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| issue(IssueCode::Unsupported))
    };
    let mut open = Vec::new();
    for attempt in &attempts {
        if ledger_state(&attempt.key)?.as_deref() == Some("claimed") {
            open.push(attempt.key.clone());
        }
    }
    if open.is_empty() {
        let base = revocation_key(&lease_id, lease.fence);
        let ack = if ledger_state(&base)?.is_some() {
            format!("{base}:operator")
        } else {
            base
        };
        open.push(ack);
    }
    for key in open {
        settle_effect(tx, &key, "leases", &lease_id, "operator_quiesced")?;
    }
    Ok(orphan)
}

/// Re-arms a parked revocation (no attempt pending or claimed) so it rebinds the current roster;
/// the way out after a confirm was rejected for a lane reassignment.
pub(crate) fn rearm_revocation(tx: &mut Tx, lease: &v1::Lease) -> Result<bool, Rejection> {
    let lease_id = ref_id(&lease.r#ref);
    let attempts = revocation_attempts(tx, &lease_id, lease.fence)?;
    if attempts.iter().any(|attempt| attempt.live) {
        return Ok(false);
    }
    let Some(latest) = latest(&attempts) else {
        return Ok(false);
    };
    retry(tx, &latest.key, latest.fence.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: &str = "env-local";

    fn id(process_ref: &str, pid: u32, start: u64, pgid: u32) -> Identity {
        Identity {
            process_ref: process_ref.into(),
            environment_id: ENV.into(),
            pid,
            start_identity: format!("procfs:{start}"),
            pgid,
        }
    }

    fn member(identity: Identity, phase: Phase) -> Member {
        Member { identity, phase }
    }

    fn owned(process_ref: &str, pid: u32, start: u64) -> v1::OwnedProcess {
        v1::OwnedProcess {
            r#ref: Some(v1::Ref {
                id: process_ref.into(),
                ..Default::default()
            }),
            environment_id: ENV.into(),
            pid,
            start_identity: format!("procfs:{start}"),
            ..Default::default()
        }
    }

    #[test]
    fn a_proof_covers_only_its_own_full_identity() {
        let mut roster = Roster(vec![member(id("p", 100, 1, 100), Phase::Quiescent(0))]);
        assert_eq!(verdict(&roster, ENV), Verdict::Quiescent);
        roster.bind_registered(&[owned("p", 100, 2)]);
        assert_eq!(roster.0.len(), 2, "same ref and pid, new start");
        assert_eq!(verdict(&roster, ENV), Verdict::Unproven);

        let mut remote = id("p", 100, 1, 100);
        remote.environment_id = "env-remote".into();
        let mut other_group = id("p", 100, 1, 7);
        other_group.pgid = 7;
        for distinct in [remote, other_group] {
            let mut roster = Roster(vec![member(id("p", 100, 1, 100), Phase::Quiescent(0))]);
            roster.bind(distinct);
            assert_eq!(roster.0.len(), 2, "env and pgid are part of the key");
        }
    }

    #[test]
    fn signalled_unknown_and_remote_identities_never_settle() {
        let quiescent = member(id("p", 1, 1, 1), Phase::Quiescent(0));
        let with = |other: Member| Roster(vec![quiescent.clone(), other]);
        let signaled = with(member(id("p", 2, 2, 2), Phase::Signaled(1)));
        assert_eq!(verdict(&signaled, ENV), Verdict::Signaled);
        let unknown = with(member(id("p", 2, 2, 2), Phase::Unknown(1)));
        assert_eq!(verdict(&unknown, ENV), Verdict::Unproven);
        let mut remote = id("p", 2, 2, 2);
        remote.environment_id = "env-remote".into();
        let remote = with(member(remote, Phase::Bound));
        assert_eq!(verdict(&remote, ENV), Verdict::AwaitsOwner);
        assert_eq!(verdict(&Roster::default(), ENV), Verdict::AwaitsOwner);
    }

    #[test]
    fn the_latest_attempt_is_numeric_not_lexical() {
        let attempt = |n: u64| Attempt {
            key: format!("lease_revocation:l:3:{n}"),
            live: false,
            fence: Fence {
                lease_id: "l".into(),
                fence: 3,
                attempt: n,
                ..Fence::default()
            },
        };
        let attempts = vec![attempt(10), attempt(9), attempt(2)];
        assert_eq!(latest(&attempts).map(|a| a.fence.attempt), Some(10));
    }

    #[test]
    fn legacy_payloads_decode_through_one_adapter() {
        let binary = decode(
            KIND_KILL_PROCESS,
            "kill:proc-a:procfs:120",
            "proc-a",
            ENV,
            &903_000u32.to_le_bytes(),
        )
        .expect("binary kill");
        assert_eq!(
            binary.roster.0,
            vec![member(id("proc-a", 903_000, 120, 903_000), Phase::Bound)]
        );
        assert_eq!(binary.intent_key(), "kill:proc-a:903000:procfs:120");
        let foreign_key = decode(
            KIND_KILL_PROCESS,
            "kill:x:procfs:1",
            "proc-a",
            ENV,
            &[1, 0, 0, 0],
        );
        assert!(foreign_key.is_none());

        let kill = br#"{"pid":5,"start_identity":"procfs:50","origin":{"Request":{"attempt":2}},"known_members":[[6,"procfs:60"]]}"#;
        let kill = decode(KIND_KILL_PROCESS, "k", "proc-k", ENV, kill).expect("json kill");
        assert_eq!(
            (kill.attempt, kill.exact, kill.guarded()),
            (2, false, false)
        );
        assert_eq!(
            kill.roster.0,
            vec![
                member(id("proc-k", 5, 50, 5), Phase::Bound),
                member(id("proc-k", 6, 60, 5), Phase::Bound),
            ]
        );
        let member_kill = br#"{"pid":5,"start_identity":"procfs:50","origin":{"Revocation":{"lease_id":"l","fence":2,"attempt":1}}}"#;
        let member_kill =
            decode(KIND_KILL_PROCESS, "k", "proc-k", ENV, member_kill).expect("member");
        assert_eq!(
            (
                member_kill.exact,
                member_kill.lease_id.as_str(),
                member_kill.fence
            ),
            (true, "l", 2),
            "a member kill keeps its fence and exact scope"
        );

        let r2 = br#"{"lease_id":"l","fence":4,"attempt":9,"holder_id":"h","processes":[{"process_ref":"p","environment_id":"env-local","pid":7,"start_identity":"procfs:70","known_members":[[8,"procfs:80"]]}]}"#;
        let r2 = decode(KIND_LEASE_REVOCATION, "k", "l", ENV, r2).expect("r2 revocation");
        assert_eq!((r2.fence, r2.attempt, r2.holder_owner.as_str()), (4, 9, ""));
        assert_eq!(
            r2.roster.0,
            vec![
                member(id("p", 7, 70, 7), Phase::Bound),
                member(id("p", 8, 80, 7), Phase::Bound)
            ]
        );
        let r1 = br#"{"lease_id":"l","fence":4,"attempt":0,"holder_id":"h","holder_environment_id":"env-local","holder_process_ref":"p","pid":7,"start_identity":"procfs:70"}"#;
        let r1 = decode(KIND_LEASE_REVOCATION, "k", "l", ENV, r1).expect("r1 revocation");
        assert_eq!(r1.roster.0, vec![member(id("p", 7, 70, 7), Phase::Bound)]);
        let no_process = br#"{"lease_id":"l","fence":4,"attempt":0,"holder_id":"h","holder_environment_id":"","holder_process_ref":null,"pid":null,"start_identity":null}"#;
        let no_process = decode(KIND_LEASE_REVOCATION, "k", "l", ENV, no_process);
        assert!(no_process.is_some_and(|f| f.roster.0.is_empty()));

        let current = Fence {
            lease_id: "l".into(),
            fence: 4,
            attempt: 10,
            roster: r2.roster.clone(),
            ..Fence::default()
        };
        let body = serde_json::to_vec(&current).expect("encode");
        assert_eq!(
            decode(KIND_LEASE_REVOCATION, "k", "l", ENV, &body),
            Some(current)
        );
        assert!(decode(KIND_LEASE_REVOCATION, "k", "l", ENV, b"\x00garbage").is_none());
        assert!(decode(KIND_KILL_PROCESS, "k", "p", ENV, b"{}").is_none());
    }
}
