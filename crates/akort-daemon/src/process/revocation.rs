//! Process-effects worker: sole consumer of `lease_revocation` and `kill_process`, woken by `process_effects_notify`.
//! Guarantee: a fence auto-releases only when its roster is one local process, observed alive as neither a group leader
//! nor a parent, whose own pid is now proven gone (no task holds it, or it names another start identity). Zombies,
//! groups, children, several identities and unreadable state are unproven: the fence stays REVOKING until the Owner's
//! `ForceRelease{confirm_quiesced}`. Live identities get a best-effort pidfd SIGKILL, written ahead to the roster and
//! never feeding a release. Group quiescence is deferred to the cgroup v2 post-merge hook H7.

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
use crate::error::{Rejection, issue};
use crate::state::ref_id;
use crate::storage::Tx;

pub const KIND_LEASE_REVOCATION: &str = "lease_revocation";
pub const KIND_KILL_PROCESS: &str = "kill_process";

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_CAP: Duration = Duration::from_secs(30);
/// New identities one roster may take; a fence that could not bind one stays unproven.
pub const MAX_ROSTER: usize = 1024;

pub fn is_process_effect_kind(kind: &str) -> bool {
    matches!(kind, KIND_LEASE_REVOCATION | KIND_KILL_PROCESS)
}

/// One process a roster must prove gone; every field is part of its proof key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub process_ref: String,
    pub environment_id: String,
    pub pid: u32,
    pub start_identity: String,
}

impl Identity {
    fn registered(process: &v1::OwnedProcess) -> Self {
        Self {
            process_ref: ref_id(&process.r#ref),
            environment_id: process.environment_id.clone(),
            pid: process.pid,
            start_identity: process.start_identity.clone(),
        }
    }
}

/// Per-identity state; the number is the attempt that observed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Bound,
    /// Verified running (a zombie included); a SIGKILL was written ahead and sent.
    Alive(u64),
    /// Its pid is held by no task, or by another start identity.
    Exited(u64),
    /// Earlier roster shapes' phases are re-observed rather than trusted.
    #[serde(
        alias = "Signaling",
        alias = "Signaled",
        alias = "Quiescent",
        alias = "Orphaned"
    )]
    Unknown(u64),
}

/// What the live observations said about the identity's process tree; only `Single` can auto-release.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    #[default]
    Unobserved,
    Single,
    /// Ever seen leading a group, with children, or with an unreadable tree.
    Grouped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub identity: Identity,
    pub phase: Phase,
    #[serde(default)]
    pub shape: Shape,
    /// Holder-lane owner the latest complete observation of this identity ran under.
    #[serde(default)]
    pub owner: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Roster(pub Vec<Member>);

impl Roster {
    /// Adds `identity` as `Bound`; `false` only when it is new and the roster is full.
    fn bind(&mut self, identity: Identity) -> bool {
        if self.0.iter().any(|member| member.identity == identity) {
            return true;
        }
        if self.0.len() >= MAX_ROSTER {
            return false;
        }
        self.0.push(Member {
            identity,
            phase: Phase::Bound,
            shape: Shape::Unobserved,
            owner: String::new(),
        });
        true
    }

    fn bind_registered(&mut self, processes: &[v1::OwnedProcess]) -> bool {
        let mut bound = true;
        for process in processes {
            bound &= self.bind(Identity::registered(process));
        }
        bound
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A local identity is not proven gone, or an identity could not be bound.
    Unproven,
    /// One local `Single` identity, proven gone: the worker may release.
    Released,
    /// Every local identity is gone, but the roster is not a single verified process: Owner attests (D-11).
    AwaitsOwner,
}

/// The one predicate for worker settle and Owner confirm.
pub fn verdict(fence: &Fence, env: &str) -> Verdict {
    let local: Vec<&Member> = fence
        .roster
        .0
        .iter()
        .filter(|member| member.identity.environment_id == env)
        .collect();
    let gone = |member: &&Member| matches!(member.phase, Phase::Exited(_));
    if fence.overflow || !local.iter().all(gone) {
        return Verdict::Unproven;
    }
    match local.as_slice() {
        [only] if fence.roster.0.len() == 1 && only.shape == Shape::Single => Verdict::Released,
        _ => Verdict::AwaitsOwner,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Revocation,
    Kill,
}

/// One intent: a lease fence, or a kill of exactly its roster.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    #[serde(skip)]
    pub kind: Kind,
    /// A revocation's lease; on a kill, the fence that must still be REVOKING for it to signal.
    pub lease_id: String,
    pub fence: u64,
    pub holder_id: String,
    /// Holder-lane owner of the latest complete observation; a confirm against another owner is stale.
    pub holder_owner: String,
    pub attempt: u64,
    /// A retry waiting for the backoff timer (a fresh or re-armed attempt runs on notification).
    #[serde(default)]
    pub backoff: bool,
    #[serde(default)]
    pub overflow: bool,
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
        let overflow = !roster.bind_registered(processes);
        Self {
            lease_id: lease_id.to_owned(),
            fence: lease.fence,
            holder_id: lease.holder_id.clone(),
            holder_owner,
            overflow,
            roster,
            ..Self::default()
        }
    }

    pub(crate) fn kill(process: &v1::OwnedProcess) -> Self {
        let mut roster = Roster::default();
        roster.bind(Identity::registered(process));
        Self {
            kind: Kind::Kill,
            roster,
            ..Self::default()
        }
    }

    fn is_lease(&self) -> bool {
        self.kind == Kind::Revocation
    }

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

fn kind_name(fence: &Fence) -> &'static str {
    match fence.kind {
        Kind::Revocation => KIND_LEASE_REVOCATION,
        Kind::Kill => KIND_KILL_PROCESS,
    }
}

/// Stages the intent; the commit inserts it (or keeps an existing row) and wakes the worker.
pub(crate) fn enqueue(tx: &mut Tx, fence: &Fence) {
    let body = serde_json::to_vec(fence).unwrap_or_default();
    let (target_kind, target_id) = fence.target();
    tx.enqueue(
        fence.intent_key(),
        kind_name(fence),
        (target_kind, &target_id),
        body,
    );
}

/// The one decode adapter: the current roster, the two earlier JSON revocation shapes, the JSON kill payloads (a
/// member kill keeps its fence), and the original binary kill (little-endian pid; its key `kill:<ref>:<start>` holds
/// the identity).
pub fn decode(kind: &str, key: &str, target_id: &str, env: &str, body: &[u8]) -> Option<Fence> {
    let identity = |process_ref: &str, environment_id: &str, pid, start: &str| Identity {
        process_ref: process_ref.to_owned(),
        environment_id: environment_id.to_owned(),
        pid,
        start_identity: start.to_owned(),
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
        let mut roster = Roster::default();
        roster.bind(identity(target_id, env, u32::from_le_bytes(bytes), start));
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
        backoff: wire.backoff,
        overflow: wire.overflow,
        roster: wire.roster,
    };
    let mut bound = true;
    for legacy in &wire.processes {
        let (process_ref, env_id) = (&legacy.process_ref, &legacy.environment_id);
        bound &= fence.roster.bind(identity(
            process_ref,
            env_id,
            legacy.pid,
            &legacy.start_identity,
        ));
        for (member, start) in &legacy.known_members {
            bound &= fence
                .roster
                .bind(identity(process_ref, env_id, *member, start));
        }
    }
    if let (Some(pid), Some(start)) = (wire.pid, wire.start_identity.as_deref()) {
        if fence_kind == Kind::Revocation {
            let process_ref = wire.holder_process_ref.as_deref().unwrap_or_default();
            let env_id = &wire.holder_environment_id;
            bound &= fence.roster.bind(identity(process_ref, env_id, pid, start));
        } else {
            fence.roster.bind(identity(target_id, env, pid, start));
            match wire.origin {
                Some(LegacyOrigin::Request { attempt }) => fence.attempt = attempt,
                Some(LegacyOrigin::Revocation {
                    lease_id,
                    fence: at,
                }) => {
                    fence.lease_id = lease_id;
                    fence.fence = at;
                }
                None => {}
            }
            for (member, member_start) in &wire.known_members {
                bound &= fence
                    .roster
                    .bind(identity(target_id, env, *member, member_start));
            }
        }
    }
    fence.overflow |= !bound;
    let valid = match fence_kind {
        Kind::Revocation => fence.guarded(),
        Kind::Kill => !fence.roster.0.is_empty(),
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
    backoff: bool,
    overflow: bool,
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
        if fence.backoff && !include_retries {
            report.retries_pending += 1;
            continue;
        }
        if !claim_effect(daemon, &effect.key, target_kind, &effect.target_id).await? {
            continue;
        }
        let retry = run(daemon, host, signaler, effect.key, fence, &env).await?;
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

/// Puts the same row back to pending with the next attempt, so a fence keeps one row for its whole life.
fn requeue(tx: &mut Tx, key: &str, mut fence: Fence, backoff: bool) -> Result<bool, Rejection> {
    fence.attempt += 1;
    fence.backoff = backoff;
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

/// Settles `key` as superseded when its lease fence moved on; `true` if it did.
fn superseded(tx: &mut Tx, key: &str, fence: &Fence) -> Result<bool, Rejection> {
    if !fence.guarded() || still_revoking(tx, fence) {
        return Ok(false);
    }
    let (target_kind, target_id) = fence.target();
    settle_effect(tx, key, target_kind, &target_id, "superseded")?;
    Ok(true)
}

/// One attempt over a claimed intent: observe every local identity, best-effort kill the live ones, conclude.
/// `true` when the intent is pending again for a retry.
async fn run(
    daemon: &AkortDaemon,
    host: &dyn ProcessHost,
    signaler: &dyn ProcessSignaler,
    key: String,
    mut fence: Fence,
    env: &str,
) -> Result<bool, Status> {
    let mut observed_owner = String::new();
    if fence.is_lease() {
        let holder = fence.holder_id.clone();
        let (current, owner) = daemon.read(|state| {
            (
                holder_processes(state, &holder),
                holder_owner(state, &holder),
            )
        });
        fence.overflow |= !fence.roster.bind_registered(&current);
        observed_owner = owner;
    }
    let attempt = fence.attempt;
    let mut alive = Vec::new();
    for member in &mut fence.roster.0 {
        let id = &member.identity;
        if id.environment_id != env {
            continue;
        }
        member.phase = match host.inspect(id.pid, &id.start_identity) {
            Liveness::Alive => {
                let single = host
                    .topology(id.pid, &id.start_identity)
                    .is_some_and(|tree| !tree.leads_group && !tree.has_children);
                member.shape = match member.shape {
                    Shape::Unobserved | Shape::Single if single => Shape::Single,
                    _ => Shape::Grouped,
                };
                alive.push((id.pid, id.start_identity.clone()));
                Phase::Alive(attempt)
            }
            Liveness::Exited | Liveness::Reused => Phase::Exited(attempt),
            Liveness::Unknown => Phase::Unknown(attempt),
        };
    }
    if !alive.is_empty() {
        let (ahead, ahead_key) = (fence.clone(), key.clone());
        let proceed = host_tx(daemon, move |tx| {
            if superseded(tx, &ahead_key, &ahead)? {
                return Ok(false);
            }
            persist(tx, &ahead_key, &ahead)?;
            Ok(true)
        })
        .await?;
        if !proceed {
            return Ok(false);
        }
        for (pid, start) in &alive {
            signaler.kill(*pid, start);
        }
    }
    let env = env.to_owned();
    host_tx(daemon, move |tx| {
        conclude(tx, &key, fence, &observed_owner, &env)
    })
    .await
}

/// Records the attempt's observation and acts on its verdict.
fn conclude(
    tx: &mut Tx,
    key: &str,
    mut fence: Fence,
    observed_owner: &str,
    env: &str,
) -> Result<bool, Rejection> {
    if superseded(tx, key, &fence)? {
        return Ok(false);
    }
    if fence.is_lease() {
        // Registrations committed since this attempt's read join as Bound, so they force another attempt.
        fence.overflow |= !fence
            .roster
            .bind_registered(&holder_processes(tx.state(), &fence.holder_id));
        let owner = holder_owner(tx.state(), &fence.holder_id);
        if owner != observed_owner {
            // Observed under another owner: incomplete for this one, so nothing is stamped and it re-observes.
            return requeue(tx, key, fence, false);
        }
        fence.holder_owner = owner;
    }
    for member in &mut fence.roster.0 {
        member.owner.clone_from(&fence.holder_owner);
    }
    let (target_kind, target_id) = fence.target();
    match verdict(&fence, env) {
        Verdict::Unproven => requeue(tx, key, fence, true),
        Verdict::AwaitsOwner if fence.is_lease() => {
            persist(tx, key, &fence)?;
            // The claimed ledger row awaits ForceRelease{confirm_quiesced}.
            set_state(tx, key, "done")?;
            Ok(false)
        }
        Verdict::Released | Verdict::AwaitsOwner => {
            persist(tx, key, &fence)?;
            if fence.is_lease() {
                settle_revocation(tx, &fence.lease_id, fence.fence)?;
            }
            settle_effect(tx, key, target_kind, &target_id, "quiescent")?;
            Ok(false)
        }
    }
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

/// Owner attestation (D-11): the latest attempt must be a complete observation under the current holder lane owner,
/// every identity in it and every current registration must be proven gone, and `verdict` must not be `Unproven`.
pub(crate) fn confirm_quiesced(tx: &mut Tx, lease: &v1::Lease) -> Result<(), Rejection> {
    if !is_revoking(lease) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let lease_id = ref_id(&lease.r#ref);
    let attempts = revocation_attempts(tx, &lease_id, lease.fence)?;
    let latest = latest(&attempts).ok_or_else(|| issue(IssueCode::GateBlocked))?;
    let owner = holder_owner(tx.state(), &lease.holder_id);
    let mut fence = latest.fence.clone();
    let observed_by_owner =
        fence.holder_owner == owner && fence.roster.0.iter().all(|member| member.owner == owner);
    if fence.holder_id != lease.holder_id || !observed_by_owner {
        return Err(issue(IssueCode::GateBlocked));
    }
    fence.overflow |= !fence
        .roster
        .bind_registered(&holder_processes(tx.state(), &lease.holder_id));
    if verdict(&fence, tx.env) == Verdict::Unproven {
        return Err(issue(IssueCode::GateBlocked));
    }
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
    Ok(())
}

/// Re-arms a parked revocation (no attempt pending or claimed) so it re-observes under the current owner;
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
    let (key, fence) = (latest.key.clone(), latest.fence.clone());
    requeue(tx, &key, fence, false)?;
    // Staging the existing key inserts nothing, but it is what makes this commit wake the worker.
    let target = lease_id.clone();
    tx.enqueue(key, KIND_LEASE_REVOCATION, ("leases", &target), Vec::new());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: &str = "env-local";

    fn id(process_ref: &str, pid: u32, start: u64) -> Identity {
        Identity {
            process_ref: process_ref.into(),
            environment_id: ENV.into(),
            pid,
            start_identity: format!("procfs:{start}"),
        }
    }

    fn member(identity: Identity, phase: Phase, shape: Shape) -> Member {
        Member {
            identity,
            phase,
            shape,
            owner: String::new(),
        }
    }

    fn fence(members: Vec<Member>) -> Fence {
        Fence {
            roster: Roster(members),
            ..Fence::default()
        }
    }

    #[test]
    fn only_one_single_process_proven_gone_releases() {
        let gone = |shape| member(id("p", 1, 1), Phase::Exited(1), shape);
        assert_eq!(
            verdict(&fence(vec![gone(Shape::Single)]), ENV),
            Verdict::Released
        );
        for shape in [Shape::Grouped, Shape::Unobserved] {
            assert_eq!(
                verdict(&fence(vec![gone(shape)]), ENV),
                Verdict::AwaitsOwner
            );
        }
        let two = fence(vec![
            gone(Shape::Single),
            member(id("p", 2, 2), Phase::Exited(1), Shape::Single),
        ]);
        assert_eq!(verdict(&two, ENV), Verdict::AwaitsOwner);
        for phase in [Phase::Bound, Phase::Alive(1), Phase::Unknown(1)] {
            let unproven = fence(vec![member(id("p", 1, 1), phase, Shape::Single)]);
            assert_eq!(verdict(&unproven, ENV), Verdict::Unproven);
        }
        let mut overflow = fence(vec![gone(Shape::Single)]);
        overflow.overflow = true;
        assert_eq!(verdict(&overflow, ENV), Verdict::Unproven);
        assert_eq!(verdict(&fence(Vec::new()), ENV), Verdict::AwaitsOwner);
    }

    #[test]
    fn the_roster_cap_counts_only_new_identities() {
        let mut roster = Roster::default();
        for pid in 0..u32::try_from(MAX_ROSTER).expect("cap fits") {
            assert!(roster.bind(id("p", pid, 1)));
        }
        assert!(
            roster.bind(id("p", 0, 1)),
            "a known identity binds at the cap"
        );
        assert!(!roster.bind(id("p", 0, 2)), "a new one does not");
        assert_eq!(roster.0.len(), MAX_ROSTER);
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
        let bound = |identity| member(identity, Phase::Bound, Shape::Unobserved);
        let binary = decode(
            KIND_KILL_PROCESS,
            "kill:proc-a:procfs:120",
            "proc-a",
            ENV,
            &903_000u32.to_le_bytes(),
        )
        .expect("binary kill");
        assert_eq!(binary.roster.0, vec![bound(id("proc-a", 903_000, 120))]);
        assert_eq!(binary.intent_key(), "kill:proc-a:903000:procfs:120");
        let foreign = decode(
            KIND_KILL_PROCESS,
            "kill:x:procfs:1",
            "a",
            ENV,
            &[1, 0, 0, 0],
        );
        assert!(foreign.is_none());

        let kill = br#"{"pid":5,"start_identity":"procfs:50","origin":{"Request":{"attempt":2}},"known_members":[[6,"procfs:60"]]}"#;
        let kill = decode(KIND_KILL_PROCESS, "k", "proc-k", ENV, kill).expect("json kill");
        assert_eq!((kill.attempt, kill.guarded()), (2, false));
        assert_eq!(
            kill.roster.0,
            vec![bound(id("proc-k", 5, 50)), bound(id("proc-k", 6, 60))]
        );
        let member_kill = br#"{"pid":5,"start_identity":"procfs:50","origin":{"Revocation":{"lease_id":"l","fence":2,"attempt":1}}}"#;
        let member_kill =
            decode(KIND_KILL_PROCESS, "k", "proc-k", ENV, member_kill).expect("member");
        assert_eq!((member_kill.lease_id.as_str(), member_kill.fence), ("l", 2));

        let r2 = br#"{"lease_id":"l","fence":4,"attempt":9,"holder_id":"h","processes":[{"process_ref":"p","environment_id":"env-local","pid":7,"start_identity":"procfs:70","known_members":[[8,"procfs:80"]]}]}"#;
        let r2 = decode(KIND_LEASE_REVOCATION, "k", "l", ENV, r2).expect("r2 revocation");
        assert_eq!((r2.fence, r2.attempt), (4, 9));
        assert_eq!(
            r2.roster.0,
            vec![bound(id("p", 7, 70)), bound(id("p", 8, 80))]
        );
        let r1 = br#"{"lease_id":"l","fence":4,"attempt":0,"holder_id":"h","holder_environment_id":"env-local","holder_process_ref":"p","pid":7,"start_identity":"procfs:70"}"#;
        let r1 = decode(KIND_LEASE_REVOCATION, "k", "l", ENV, r1).expect("r1 revocation");
        assert_eq!(r1.roster.0, vec![bound(id("p", 7, 70))]);
        let r3 = br#"{"lease_id":"l","fence":4,"attempt":3,"holder_id":"h","holder_owner":"o","roster":[{"identity":{"process_ref":"p","environment_id":"env-local","pid":7,"start_identity":"procfs:70","pgid":7},"phase":{"Quiescent":2}}]}"#;
        let r3 = decode(KIND_LEASE_REVOCATION, "k", "l", ENV, r3).expect("r3 roster");
        assert_eq!(
            r3.roster.0[0].phase,
            Phase::Unknown(2),
            "re-observed, never trusted"
        );

        let current = Fence {
            lease_id: "l".into(),
            fence: 4,
            attempt: 10,
            backoff: true,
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
