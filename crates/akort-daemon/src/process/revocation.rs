//! Process-effects worker: sole consumer of `lease_revocation` and `kill_process`, woken by `process_effects_notify`.
//! Every intent carries a roster of full identities (ref, pid, start identity, pgid), each moving `Bound →
//! Signaling(n) → Signaled(n) → Quiescent(n) | Orphaned(n) | Unknown(n)`; a lease fence and a lease-less direct kill
//! run the same step. Write-ahead: the observed roster, every `Signaling` member included, is committed to the claimed
//! intent before any pidfd signal, so a reclaim resumes from it. Identities never leave a roster, attempts are numeric,
//! and worker settle and Owner confirm both read the one pure `verdict`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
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

pub fn is_process_effect_kind(kind: &str) -> bool {
    matches!(kind, KIND_LEASE_REVOCATION | KIND_KILL_PROCESS)
}

/// One process a roster must quiesce. `(process_ref, pid, start_identity)` is its proof key.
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

    fn same(&self, other: &Self) -> bool {
        self.process_ref == other.process_ref
            && self.pid == other.pid
            && self.start_identity == other.start_identity
    }

    fn is(&self, pid: u32, start_identity: &str) -> bool {
        self.pid == pid && self.start_identity == start_identity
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
    /// Written ahead of the signal; a reclaim finds it and signals again.
    Signaling(u64),
    /// A signal was delivered or found the identity gone; the next attempt re-checks the group.
    Signaled(u64),
    Quiescent(u64),
    /// The leader is gone and its PGID holds processes not provably its own: never signalled, Owner attests.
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
    /// Adds `identity` as `Bound` unless the roster already holds it.
    fn bind(&mut self, identity: Identity) {
        if !self.0.iter().any(|member| member.identity.same(&identity)) {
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

/// The one predicate: the worker settles only on `Quiescent`; Owner confirm accepts `Quiescent | AwaitsOwner`.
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

/// One intent: a lease fence (`lease_id` set) or a direct `KillProcess` (`lease_id` empty, `roster[0]` requested).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    pub lease_id: String,
    pub fence: u64,
    pub holder_id: String,
    /// Owner of the holder lane when this attempt last ran; a confirm against another owner is stale.
    pub holder_owner: String,
    pub attempt: u64,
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
            attempt: 0,
            roster,
        }
    }

    pub(crate) fn kill(process: &v1::OwnedProcess) -> Self {
        let mut roster = Roster::default();
        roster.bind_registered(std::slice::from_ref(process));
        Self {
            roster,
            ..Self::default()
        }
    }

    fn is_lease(&self) -> bool {
        !self.lease_id.is_empty()
    }

    fn target(&self) -> (&'static str, &str) {
        if self.is_lease() {
            ("leases", &self.lease_id)
        } else {
            ("processes", &self.roster.0[0].identity.process_ref)
        }
    }

    pub fn intent_key(&self) -> String {
        let (base, separator) = if self.is_lease() {
            (revocation_key(&self.lease_id, self.fence), ':')
        } else {
            let requested = &self.roster.0[0].identity;
            let (process_ref, pid) = (&requested.process_ref, requested.pid);
            (
                format!("kill:{process_ref}:{pid}:{}", requested.start_identity),
                '#',
            )
        };
        match self.attempt {
            0 => base,
            attempt => format!("{base}{separator}{attempt}"),
        }
    }

    fn next(self) -> Self {
        Self {
            attempt: self.attempt + 1,
            ..self
        }
    }
}

fn revocation_key(lease_id: &str, fence: u64) -> String {
    format!("{KIND_LEASE_REVOCATION}:{lease_id}:{fence}")
}

pub(crate) fn enqueue(tx: &mut Tx, fence: &Fence) {
    let kind = if fence.is_lease() {
        KIND_LEASE_REVOCATION
    } else {
        KIND_KILL_PROCESS
    };
    let body = serde_json::to_vec(fence).unwrap_or_default();
    tx.enqueue(fence.intent_key(), kind, fence.target(), body);
}

/// The one decode adapter: the current roster, the two earlier JSON revocation shapes, the JSON kill payload,
/// and the original binary kill (little-endian pid; its key `kill:<ref>:<start identity>` holds the identity).
pub fn decode(kind: &str, key: &str, target_id: &str, env: &str, body: &[u8]) -> Option<Fence> {
    let identity = |process_ref: &str, environment_id: &str, pid, start: &str, pgid| Identity {
        process_ref: process_ref.to_owned(),
        environment_id: environment_id.to_owned(),
        pid,
        start_identity: start.to_owned(),
        pgid,
    };
    if kind == KIND_KILL_PROCESS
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
            roster,
            ..Fence::default()
        });
    }
    let wire: Wire = serde_json::from_slice(body).ok()?;
    let mut roster = wire.roster;
    for bound in &wire.processes {
        let leader = identity(
            &bound.process_ref,
            &bound.environment_id,
            bound.pid,
            &bound.start_identity,
            bound.pid,
        );
        roster.bind(leader);
        for (pid, start) in &bound.known_members {
            roster.bind(identity(
                &bound.process_ref,
                &bound.environment_id,
                *pid,
                start,
                bound.pid,
            ));
        }
    }
    let mut attempt = wire.attempt;
    if let (Some(pid), Some(start)) = (wire.pid, wire.start_identity.as_deref()) {
        if kind == KIND_LEASE_REVOCATION {
            let process_ref = wire.holder_process_ref.as_deref().unwrap_or_default();
            roster.bind(identity(
                process_ref,
                &wire.holder_environment_id,
                pid,
                start,
                pid,
            ));
        } else {
            roster.bind(identity(target_id, env, pid, start, pid));
            for (member, member_start) in &wire.known_members {
                roster.bind(identity(target_id, env, *member, member_start, pid));
            }
            if let Some(LegacyOrigin::Request { attempt: legacy }) = wire.origin {
                attempt = legacy;
            }
        }
    }
    let fence = Fence {
        lease_id: wire.lease_id,
        fence: wire.fence,
        holder_id: wire.holder_id,
        holder_owner: wire.holder_owner,
        attempt,
        roster,
    };
    let valid = if kind == KIND_LEASE_REVOCATION {
        fence.is_lease()
    } else {
        !fence.is_lease() && !fence.roster.0.is_empty()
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
    Request {
        attempt: u64,
    },
    #[allow(dead_code)]
    Revocation(serde::de::IgnoredAny),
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

/// Re-observes every local identity by its own identity and adds group members proven continuous.
fn observe(host: &dyn ProcessHost, roster: &Roster, env: &str, attempt: u64) -> Roster {
    let is_local = |member: &Member| member.identity.environment_id == env;
    let pgids: BTreeSet<u32> = roster
        .local(env)
        .map(|member| member.identity.pgid)
        .collect();
    // Snapshot before any liveness check: a leader verified alive afterwards proves its PGID was not reused.
    let groups: BTreeMap<u32, Option<Vec<(u32, String)>>> = pgids
        .into_iter()
        .map(|pgid| (pgid, host.group_members(pgid)))
        .collect();
    let liveness: Vec<Option<Liveness>> = roster
        .0
        .iter()
        .map(|member| {
            is_local(member)
                .then(|| host.inspect(member.identity.pid, &member.identity.start_identity))
        })
        .collect();
    // A PGID is reused only after its group empties, so a snapshot holding the live leader or any rostered
    // identity is the same group; without such an anchor nothing new in it is trusted.
    let anchored = |pgid: u32, snapshot: &[(u32, String)]| {
        roster.0.iter().zip(&liveness).any(|(member, live)| {
            let id = &member.identity;
            (id.pgid == pgid && id.is_leader() && *live == Some(Liveness::Alive))
                || snapshot.iter().any(|(pid, start)| id.is(*pid, start))
        })
    };
    let mut next = roster.clone();
    for (member, live) in next.0.iter_mut().zip(&liveness) {
        let Some(live) = live else { continue };
        let id = &member.identity;
        member.phase = match live {
            Liveness::Alive => Phase::Signaling(attempt),
            Liveness::Unknown => Phase::Unknown(attempt),
            // A reused leader pid means its group emptied; a non-leader is proven by its own identity alone.
            Liveness::Reused => Phase::Quiescent(attempt),
            Liveness::Exited if !id.is_leader() => Phase::Quiescent(attempt),
            Liveness::Exited => match &groups[&id.pgid] {
                None => Phase::Unknown(attempt),
                Some(snapshot) if snapshot.iter().all(|(pid, _)| *pid == id.pid) => {
                    Phase::Quiescent(attempt)
                }
                Some(snapshot) if anchored(id.pgid, snapshot) => Phase::Quiescent(attempt),
                Some(_) => Phase::Orphaned(attempt),
            },
        };
    }
    for (pgid, snapshot) in &groups {
        let Some(snapshot) = snapshot else { continue };
        if !anchored(*pgid, snapshot) {
            continue;
        }
        let Some(owner) = roster
            .0
            .iter()
            .find(|member| member.identity.pgid == *pgid && member.identity.is_leader())
            .or_else(|| roster.0.iter().find(|member| member.identity.pgid == *pgid))
            .map(|member| member.identity.clone())
        else {
            continue;
        };
        for (pid, start) in snapshot {
            if next.0.iter().any(|member| member.identity.is(*pid, start)) {
                continue;
            }
            next.0.push(Member {
                identity: Identity {
                    pid: *pid,
                    start_identity: start.clone(),
                    pgid: *pgid,
                    ..owner.clone()
                },
                phase: Phase::Signaling(attempt),
            });
        }
    }
    next
}

#[derive(Debug, Default, Clone, Copy)]
struct Tally {
    signaled: bool,
    failed: bool,
}

/// Signals every written-ahead `Signaling` identity through its own pidfd. A failure stays `Signaling`.
fn signal(signaler: &dyn ProcessSignaler, fence: &mut Fence, env: &str) -> Tally {
    let mut tally = Tally::default();
    for member in &mut fence.roster.0 {
        if member.identity.environment_id != env || !matches!(member.phase, Phase::Signaling(_)) {
            continue;
        }
        match signaler.kill(member.identity.pid, &member.identity.start_identity) {
            SignalOutcome::Signaled => {
                tally.signaled = true;
                member.phase = Phase::Signaled(fence.attempt);
            }
            SignalOutcome::NotRunning => member.phase = Phase::Signaled(fence.attempt),
            SignalOutcome::Failed(_) => tally.failed = true,
        }
    }
    tally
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
        if fence.attempt > 0 && !include_retries {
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

/// One attempt of the machine over a claimed intent; `true` when it enqueued its next attempt.
async fn run(
    daemon: &AkortDaemon,
    host: &dyn ProcessHost,
    signaler: &dyn ProcessSignaler,
    key: String,
    mut fence: Fence,
    env: &str,
) -> Result<bool, Status> {
    if fence.is_lease() {
        let current = daemon.read(|state| holder_processes(state, &fence.holder_id));
        fence.roster.bind_registered(&current);
    }
    fence.roster = observe(host, &fence.roster, env, fence.attempt);
    let signaling = fence
        .roster
        .local(env)
        .any(|member| matches!(member.phase, Phase::Signaling(_)));
    if signaling {
        let (ahead, key) = (fence.clone(), key.clone());
        let proceed = host_tx(daemon, move |tx| {
            if ahead.is_lease() && !still_revoking(tx, &ahead) {
                settle_effect(tx, &key, "leases", &ahead.lease_id, "superseded")?;
                return Ok(false);
            }
            persist(tx, &key, &ahead)?;
            Ok(true)
        })
        .await?;
        if !proceed {
            return Ok(false);
        }
    }
    let tally = signal(signaler, &mut fence, env);
    let env = env.to_owned();
    host_tx(daemon, move |tx| conclude(tx, &key, fence, tally, &env)).await
}

/// Records the attempt's roster and acts on its verdict.
fn conclude(
    tx: &mut Tx,
    key: &str,
    mut fence: Fence,
    tally: Tally,
    env: &str,
) -> Result<bool, Rejection> {
    if !fence.is_lease() {
        persist(tx, key, &fence)?;
        let verdict = verdict(&fence.roster, env);
        let unknown = fence
            .roster
            .local(env)
            .any(|member| matches!(member.phase, Phase::Unknown(_)));
        let label = if tally.failed {
            "failed"
        } else if unknown {
            "unknown"
        } else if tally.signaled {
            "signaled"
        } else if fence.roster.orphan(env).is_some() {
            "orphaned"
        } else {
            "not_running"
        };
        let process_id = fence.roster.0[0].identity.process_ref.clone();
        settle_effect(tx, key, "processes", &process_id, label)?;
        if verdict == Verdict::Unproven {
            enqueue(tx, &fence.next());
            return Ok(true);
        }
        return Ok(false);
    }
    if !still_revoking(tx, &fence) {
        settle_effect(tx, key, "leases", &fence.lease_id, "superseded")?;
        return Ok(false);
    }
    // Registrations committed since this attempt's read join unproven, so they force another attempt.
    fence.holder_owner = holder_owner(tx.state(), &fence.holder_id);
    fence
        .roster
        .bind_registered(&holder_processes(tx.state(), &fence.holder_id));
    persist(tx, key, &fence)?;
    match verdict(&fence.roster, env) {
        Verdict::Quiescent => {
            settle_revocation(tx, &fence.lease_id, fence.fence)?;
            settle_effect(tx, key, "leases", &fence.lease_id, "quiescent")?;
            Ok(false)
        }
        Verdict::AwaitsOwner => {
            if let Some(observation) = fence.roster.orphan(env) {
                record_orphan(tx, &fence.lease_id, observation)?;
            }
            // The claimed ledger row awaits ForceRelease{confirm_quiesced}.
            retire(tx, key)?;
            Ok(false)
        }
        verdict @ (Verdict::Unproven | Verdict::Signaled) => {
            let only_unknown = verdict == Verdict::Unproven
                && !fence
                    .roster
                    .local(env)
                    .any(|member| matches!(member.phase, Phase::Bound | Phase::Signaling(_)));
            let outcome = if only_unknown { "unknown" } else { "busy" };
            settle_effect(tx, key, "leases", &fence.lease_id, outcome)?;
            enqueue(tx, &fence.next());
            Ok(true)
        }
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

/// Every revocation attempt of `lease_id` at `fence`, by decoded payload; an unreadable one blocks.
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

/// The highest attempt by its numeric field, never by key text or cursor.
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
    enqueue(tx, &latest.fence.clone().next());
    Ok(true)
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

    /// `(pid, start, pgid)` rows: liveness and group membership by the current occupant.
    struct Host(Vec<(u32, u64, u32)>);

    impl ProcessHost for Host {
        fn inspect(&self, pid: u32, start_identity: &str) -> Liveness {
            match self.0.iter().find(|(p, _, _)| *p == pid) {
                None => Liveness::Exited,
                Some((_, start, _)) if format!("procfs:{start}") == start_identity => {
                    Liveness::Alive
                }
                Some(_) => Liveness::Reused,
            }
        }

        fn group_members(&self, pgid: u32) -> Option<Vec<(u32, String)>> {
            Some(
                self.0
                    .iter()
                    .filter(|(_, _, group)| *group == pgid)
                    .map(|(pid, start, _)| (*pid, format!("procfs:{start}")))
                    .collect(),
            )
        }
    }

    #[test]
    fn a_proof_covers_only_its_own_full_identity_across_pid_reuse() {
        let mut roster = Roster(vec![member(id("p", 100, 1, 100), Phase::Quiescent(0))]);
        assert_eq!(verdict(&roster, ENV), Verdict::Quiescent);
        roster.bind_registered(&[owned("p", 100, 2)]);
        assert_eq!(
            roster.0.len(),
            2,
            "same ref and pid, new start: a new identity"
        );
        assert_eq!(verdict(&roster, ENV), Verdict::Unproven);
    }

    #[test]
    fn an_orphan_proof_belongs_to_one_identity_not_its_pgid() {
        let roster = Roster(vec![member(id("p", 700, 1, 700), Phase::Bound)]);
        let observed = observe(&Host(vec![(701, 3, 700)]), &roster, ENV, 4);
        assert_eq!(
            observed.0,
            vec![member(id("p", 700, 1, 700), Phase::Orphaned(4))]
        );
        assert_eq!(
            observed.orphan(ENV).as_deref(),
            Some("orphaned:p:700:procfs:1")
        );
        assert_eq!(verdict(&observed, ENV), Verdict::AwaitsOwner);
        for replacement in [owned("p", 700, 9), owned("q", 700, 9)] {
            let mut inherited = observed.clone();
            inherited.bind_registered(&[replacement]);
            assert_eq!(verdict(&inherited, ENV), Verdict::Unproven);
        }
    }

    #[test]
    fn a_rostered_member_anchors_its_group_after_the_leader_dies() {
        let roster = Roster(vec![
            member(id("p", 10, 1, 10), Phase::Signaling(0)),
            member(id("p", 11, 2, 10), Phase::Signaling(0)),
        ]);
        let observed = observe(&Host(vec![(11, 2, 10), (12, 3, 10)]), &roster, ENV, 0);
        assert_eq!(
            observed.0,
            vec![
                member(id("p", 10, 1, 10), Phase::Quiescent(0)),
                member(id("p", 11, 2, 10), Phase::Signaling(0)),
                member(id("p", 12, 3, 10), Phase::Signaling(0)),
            ]
        );
    }

    #[test]
    fn signalled_unknown_and_remote_identities_never_settle() {
        let quiescent = member(id("p", 1, 1, 1), Phase::Quiescent(0));
        let with = |other: Member| Roster(vec![quiescent.clone(), other]);
        assert_eq!(
            verdict(&with(member(id("p", 2, 2, 2), Phase::Signaled(1))), ENV),
            Verdict::Signaled
        );
        assert_eq!(
            verdict(&with(member(id("p", 2, 2, 2), Phase::Unknown(1))), ENV),
            Verdict::Unproven
        );
        let mut remote = id("p", 2, 2, 2);
        remote.environment_id = "env-remote".into();
        assert_eq!(
            verdict(&with(member(remote, Phase::Bound)), ENV),
            Verdict::AwaitsOwner
        );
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
        assert!(
            decode(
                KIND_KILL_PROCESS,
                "kill:other:procfs:1",
                "proc-a",
                ENV,
                &[1, 0, 0, 0]
            )
            .is_none()
        );

        let kill = br#"{"pid":5,"start_identity":"procfs:50","origin":{"Request":{"attempt":2}},"known_members":[[6,"procfs:60"]]}"#;
        let kill = decode(KIND_KILL_PROCESS, "k", "proc-k", ENV, kill).expect("json kill");
        assert_eq!(kill.attempt, 2);
        assert_eq!(
            kill.roster.0,
            vec![
                member(id("proc-k", 5, 50, 5), Phase::Bound),
                member(id("proc-k", 6, 60, 5), Phase::Bound),
            ]
        );
        let member_kill = br#"{"pid":5,"start_identity":"procfs:50","origin":{"Revocation":{"lease_id":"l","fence":2,"attempt":1}}}"#;
        assert!(decode(KIND_KILL_PROCESS, "k", "proc-k", ENV, member_kill).is_some());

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
        assert!(
            decode(KIND_LEASE_REVOCATION, "k", "l", ENV, no_process)
                .is_some_and(|f| f.roster.0.is_empty())
        );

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
