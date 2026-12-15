//! Process-effects worker: sole consumer of `lease_revocation` and `kill_process`, woken by `process_effects_notify`.

use std::sync::Arc;
use std::time::Duration;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tonic::Status;

use super::{Liveness, ProcessHost, ProcfsHost, drop_lease, fenced_lease, is_revoking};
use crate::daemon::AkortDaemon;
use crate::error::{Rejection, invalid, issue, not_found};
use crate::state::ref_id;
use crate::storage::Tx;

pub const KIND_LEASE_REVOCATION: &str = "lease_revocation";
pub const KIND_KILL_PROCESS: &str = "kill_process";

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_CAP: Duration = Duration::from_secs(30);

pub fn is_process_effect_kind(kind: &str) -> bool {
    matches!(kind, KIND_LEASE_REVOCATION | KIND_KILL_PROCESS)
}

/// The holder identity captured from `processes` when the lease was forced into REVOKING.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationPayload {
    pub lease_id: String,
    pub fence: u64,
    pub attempt: u32,
    pub holder_id: String,
    pub holder_environment_id: String,
    pub holder_process_ref: Option<String>,
    pub pid: Option<u32>,
    pub start_identity: Option<String>,
}

impl RevocationPayload {
    pub fn intent_key(&self) -> String {
        let base = revocation_key(&self.lease_id, self.fence);
        match self.attempt {
            0 => base,
            attempt => format!("{base}:{attempt}"),
        }
    }

    /// The pid and identity to inspect, only when the holder's process lives on this host.
    fn local_process(&self, env: &str) -> Option<(&str, u32, &str)> {
        if self.holder_environment_id != env {
            return None;
        }
        Some((
            self.holder_process_ref.as_deref()?,
            self.pid?,
            self.start_identity.as_deref()?,
        ))
    }
}

fn revocation_key(lease_id: &str, fence: u64) -> String {
    format!("{KIND_LEASE_REVOCATION}:{lease_id}:{fence}")
}

fn kill_key(process_id: &str, start_identity: &str) -> String {
    format!("kill:{process_id}:{start_identity}")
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

pub(crate) fn enqueue_kill(tx: &mut Tx, process: &v1::OwnedProcess) {
    let process_id = ref_id(&process.r#ref);
    tx.enqueue(
        kill_key(&process_id, &process.start_identity),
        KIND_KILL_PROCESS,
        ("processes", &process_id),
        process.pid.to_le_bytes().to_vec(),
    );
}

/// Terminates a process group whose identity the caller has just verified `Alive`.
pub trait ProcessSignaler: Send + Sync {
    fn kill_group(&self, pid: u32);
}

/// SIGKILL to the process group, falling back to the single process (`mcp/pool.rs` pattern).
#[derive(Debug, Default, Clone, Copy)]
pub struct GroupKill;

impl ProcessSignaler for GroupKill {
    #[cfg(unix)]
    fn kill_group(&self, pid: u32) {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return;
        };
        let signal = rustix::process::Signal::KILL;
        if rustix::process::kill_process_group(pid, signal).is_err() {
            let _ = rustix::process::kill_process(pid, signal);
        }
    }

    #[cfg(not(unix))]
    fn kill_group(&self, _pid: u32) {}
}

/// Starts the process-effects worker; it exits on daemon shutdown.
pub fn spawn_revocation_worker(daemon: Arc<AkortDaemon>) -> tokio::task::JoinHandle<()> {
    spawn_process_effects_worker(daemon, Arc::new(ProcfsHost), Arc::new(GroupKill))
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
            match drain_process_effects(&daemon, host.as_ref(), signaler.as_ref(), include_retries)
                .await
            {
                Ok(report) if report.retries_pending == 0 => backoff = None,
                Ok(_) => {
                    backoff = Some(backoff.map_or(RETRY_BASE, |delay| (delay * 2).min(RETRY_CAP)));
                }
                Err(status) => {
                    if *shutdown.borrow() {
                        break;
                    }
                    tracing::warn!(%status, "process-effects drain failed; retrying");
                    backoff = Some(backoff.map_or(RETRY_BASE, |delay| (delay * 2).min(RETRY_CAP)));
                }
            }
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
    /// Revocation retry attempts left pending for the backoff timer.
    pub retries_pending: usize,
}

struct PendingEffect {
    key: String,
    kind: String,
    target_id: String,
    payload: Vec<u8>,
}

/// One pass over pending process effects; `include_retries` also runs revocation retry attempts.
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
        if effect.kind == KIND_KILL_PROCESS {
            run_kill(daemon, host, signaler, &effect).await?;
            report.processed += 1;
            continue;
        }
        let Ok(payload) = serde_json::from_slice::<RevocationPayload>(&effect.payload) else {
            tracing::warn!(key = %effect.key, "undecodable lease_revocation payload; parking it");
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
        if run_revocation(daemon, host, &effect, payload).await? {
            report.retries_pending += 1;
        }
        report.processed += 1;
    }
    Ok(report)
}

/// Claims the intent and its `effect_ledger` row; `None` if it was settled meanwhile.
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

async fn run_kill(
    daemon: &AkortDaemon,
    host: &dyn ProcessHost,
    signaler: &dyn ProcessSignaler,
    effect: &PendingEffect,
) -> Result<(), Status> {
    if !claim_effect(daemon, &effect.key, "processes", &effect.target_id).await? {
        return Ok(());
    }
    let start_identity = effect
        .key
        .strip_prefix(&format!("kill:{}:", effect.target_id))
        .filter(|identity| !identity.is_empty());
    let pid = <[u8; 4]>::try_from(effect.payload.as_slice()).map(u32::from_le_bytes);
    let outcome = match (pid, start_identity) {
        (Ok(pid), Some(identity)) => match host.inspect(pid, identity) {
            Liveness::Alive => {
                signaler.kill_group(pid);
                "signaled"
            }
            Liveness::Exited => "exited",
            Liveness::Reused => "reused",
            Liveness::Unknown => "unknown",
        },
        _ => "undecodable",
    };
    settle(daemon, &effect.key, "processes", &effect.target_id, outcome).await
}

/// Proves the old holder quiescent or schedules the next step; `true` when a retry attempt was enqueued.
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
    let liveness = payload
        .local_process(&env)
        .map(|(_, pid, identity)| host.inspect(pid, identity));
    let key = effect.key.clone();
    host_tx(daemon, move |tx| {
        let still_revoking = tx
            .get::<v1::Lease>(&payload.lease_id)
            .is_some_and(|lease| lease.fence == payload.fence && is_revoking(lease));
        if !still_revoking {
            settle_effect(tx, &key, "leases", &payload.lease_id, "superseded")?;
            return Ok(false);
        }
        match liveness {
            Some(Liveness::Exited | Liveness::Reused) => {
                settle_revocation(tx, &payload.lease_id, payload.fence)?;
                let outcome = if liveness == Some(Liveness::Exited) {
                    "exited"
                } else {
                    "reused"
                };
                settle_effect(tx, &key, "leases", &payload.lease_id, outcome)?;
                Ok(false)
            }
            Some(state @ (Liveness::Alive | Liveness::Unknown)) => {
                if state == Liveness::Alive
                    && let Some((process_id, pid, identity)) = payload.local_process(tx.env)
                {
                    tx.enqueue(
                        kill_key(process_id, identity),
                        KIND_KILL_PROCESS,
                        ("processes", process_id),
                        pid.to_le_bytes().to_vec(),
                    );
                }
                let outcome = if state == Liveness::Alive {
                    "alive"
                } else {
                    "unknown"
                };
                settle_effect(tx, &key, "leases", &payload.lease_id, outcome)?;
                enqueue_revocation(
                    tx,
                    RevocationPayload {
                        attempt: payload.attempt + 1,
                        ..payload
                    },
                );
                Ok(true)
            }
            None => {
                // No local process: the claimed ledger row waits for ForceRelease{confirm_quiesced}.
                retire(tx, &key)?;
                Ok(false)
            }
        }
    })
    .await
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

/// Operator attestation (D-11): only a REVOKING lease whose captured holder has no local process.
pub(crate) fn confirm_quiesced(tx: &mut Tx, lease: &v1::Lease) -> Result<(), Rejection> {
    if !is_revoking(lease) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let lease_id = ref_id(&lease.r#ref);
    let base = revocation_key(&lease_id, lease.fence);
    let body: Vec<u8> = tx
        .sql
        .query_row(
            "SELECT payload FROM outbox WHERE intent_key = ?1",
            params![base],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?
        .ok_or_else(not_found)?;
    let payload: RevocationPayload = serde_json::from_slice(&body).map_err(|_| invalid())?;
    if payload.local_process(tx.env).is_some() {
        return Err(issue(IssueCode::GateBlocked));
    }
    settle_revocation(tx, &lease_id, lease.fence)?;
    settle_effect(tx, &base, "leases", &lease_id, "operator_quiesced")
}
