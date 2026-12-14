//! SQLite WAL event store: one writer thread per state database, an atomic commit of projection
//! rows + ordered events + receipt + outbox, and short read transactions on a separate connection.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::thread::JoinHandle;

use akort_proto::v1;
use akort_proto::v1::event::Change;
use chrono::{DateTime, Utc};
use parking_lot::{Mutex, RwLock};
use prost::Message;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast, oneshot};

use crate::clock::digest_hex;
use crate::error::{DaemonError, issue};
use crate::state::{DaemonState, Entity, InternalState, Tables};
use crate::stream::{EventScope, event_scope, receipt_scope};

pub const DATABASE_FILE: &str = "akortd.sqlite3";
const INTERNAL_SNAPSHOT_KEY: &str = "internal";
const MAILBOX_DEPTH: usize = 256;
const EVENT_FANOUT_DEPTH: usize = 1024;

/// Append-only migrations: never rewrite a shipped entry, add a new numbered file instead.
const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("../migrations/0001_initial.sql")),
    (2, include_str!("../migrations/0002_staged_chunks.sql")),
    (
        3,
        include_str!("../migrations/0003_outbox_targets_event_scope.sql"),
    ),
    (
        4,
        include_str!("../migrations/0004_receipt_format_and_scrub.sql"),
    ),
];

#[derive(Debug, Clone)]
pub struct CommitBatch {
    pub events: Vec<(u64, v1::Event, EventScope)>,
    pub head: u64,
}

/// What a decision returns when it accepts a command.
#[derive(Debug, Clone, Default)]
pub struct Accepted {
    pub phase: Option<v1::ReceiptPhase>,
    pub revision: u64,
    pub result: Option<v1::Ref>,
}

impl Accepted {
    pub fn intent(revision: u64, result: Option<v1::Ref>) -> Self {
        Self {
            phase: Some(v1::ReceiptPhase::Accepted),
            revision,
            result,
        }
    }

    pub fn completed(revision: u64, result: Option<v1::Ref>) -> Self {
        Self {
            phase: Some(v1::ReceiptPhase::Completed),
            revision,
            result,
        }
    }
}

pub type Decision = Result<Accepted, crate::error::Rejection>;

/// Identity and canonical bytes of one client command, used for durable idempotent replay.
#[derive(Debug, Clone)]
pub struct CommandEnvelope {
    pub method: &'static str,
    pub actor: String,
    pub device: String,
    pub request_id: String,
    pub target: Option<v1::Target>,
    pub request: Vec<u8>,
}

type Undo = Box<dyn FnOnce(&mut Tables) + Send>;

struct RowWrite {
    kind: &'static str,
    key: String,
    body: Option<Vec<u8>>,
}

struct OutboxIntent {
    key: String,
    kind: String,
    target_kind: &'static str,
    target_id: String,
    payload: Vec<u8>,
}

/// Decision-scoped view of the writer: mutations are recorded for the commit and undoable on rejection.
pub struct Tx<'a> {
    state: &'a mut DaemonState,
    pub sql: &'a Connection,
    pub now: DateTime<Utc>,
    pub env: &'a str,
    pub actor: &'a str,
    pub device: &'a str,
    pub request_id: Option<&'a str>,
    pub next_cursor: u64,
    undo: Vec<Undo>,
    writes: Vec<RowWrite>,
    events: Vec<(Change, EventScope)>,
    settled_receipts: Vec<(String, v1::Receipt)>,
    outbox: Vec<OutboxIntent>,
    internal_backup: Option<InternalState>,
}

impl<'a> Tx<'a> {
    pub fn state(&self) -> &DaemonState {
        self.state
    }

    pub fn get<T: Entity>(&self, key: &str) -> Option<&T> {
        T::table(&self.state.tables).get(key)
    }

    pub fn rows<T: Entity>(&self) -> &std::collections::BTreeMap<String, T> {
        T::table(&self.state.tables)
    }

    pub fn put<T: Entity>(&mut self, value: T) {
        let key = value.key();
        let event = value.change().unwrap_or_else(|| {
            Change::Invalidated(v1::Ref {
                kind: T::KIND.to_owned(),
                id: key.clone(),
                revision: 0,
                environment_id: self.env.to_owned(),
            })
        });
        let body = value.encode_to_vec();
        let previous = T::table_mut(&mut self.state.tables).insert(key.clone(), value);
        let scope = event_scope(self.state, &event);
        let undo_key = key.clone();
        self.undo.push(Box::new(move |tables| {
            let table = T::table_mut(tables);
            match previous {
                Some(old) => {
                    table.insert(undo_key, old);
                }
                None => {
                    table.remove(&undo_key);
                }
            }
        }));
        self.writes.push(RowWrite {
            kind: T::KIND,
            key,
            body: Some(body),
        });
        self.events.push((event, scope));
    }

    /// Removes a row; its deletion event keeps the scope of the row's last value.
    pub fn remove<T: Entity>(&mut self, key: &str) -> Option<T> {
        let deleted = Change::Deleted(v1::Ref {
            kind: T::KIND.to_owned(),
            id: key.to_owned(),
            revision: 0,
            environment_id: self.env.to_owned(),
        });
        let last = T::table(&self.state.tables).get(key)?.change();
        let scope = event_scope(self.state, last.as_ref().unwrap_or(&deleted));
        let previous = T::table_mut(&mut self.state.tables).remove(key)?;
        let restore = previous.clone();
        let undo_key = key.to_owned();
        self.undo.push(Box::new(move |tables| {
            T::table_mut(tables).insert(undo_key, restore);
        }));
        self.writes.push(RowWrite {
            kind: T::KIND,
            key: key.to_owned(),
            body: None,
        });
        self.events.push((deleted, scope));
        Some(previous)
    }

    pub fn internal(&mut self) -> &mut InternalState {
        if self.internal_backup.is_none() {
            self.internal_backup = Some(self.state.internal.clone());
        }
        &mut self.state.internal
    }

    pub fn internal_ref(&self) -> &InternalState {
        &self.state.internal
    }

    pub fn emit(&mut self, change: Change) {
        let scope = event_scope(self.state, &change);
        self.events.push((change, scope));
    }

    pub fn settle_receipt(&mut self, actor: impl Into<String>, receipt: v1::Receipt) {
        if receipt.client_request_id.is_empty() {
            return;
        }
        self.settled_receipts.push((actor.into(), receipt));
    }

    /// Records an idempotent effect intent against its target entity; a repeated key keeps the first.
    pub fn enqueue(
        &mut self,
        key: impl Into<String>,
        kind: impl Into<String>,
        target: (&'static str, &str),
        payload: Vec<u8>,
    ) {
        self.outbox.push(OutboxIntent {
            key: key.into(),
            kind: kind.into(),
            target_kind: target.0,
            target_id: target.1.to_owned(),
            payload,
        });
    }

    pub fn next_id(&mut self, prefix: &str) -> String {
        let internal = self.internal();
        internal.sequence += 1;
        format!("{prefix}-{:06}", internal.sequence)
    }

    pub fn make_ref(&self, kind: &str, id: &str, revision: u64) -> v1::Ref {
        v1::Ref {
            kind: kind.to_owned(),
            id: id.to_owned(),
            revision,
            environment_id: self.env.to_owned(),
        }
    }

    fn into_staged(self) -> Staged {
        Staged {
            undo: self.undo,
            writes: self.writes,
            events: self.events,
            settled_receipts: self.settled_receipts,
            outbox: self.outbox,
            internal_backup: self.internal_backup,
        }
    }
}

#[derive(Default)]
struct Staged {
    undo: Vec<Undo>,
    writes: Vec<RowWrite>,
    events: Vec<(Change, EventScope)>,
    settled_receipts: Vec<(String, v1::Receipt)>,
    outbox: Vec<OutboxIntent>,
    internal_backup: Option<InternalState>,
}

impl Staged {
    fn rollback(&mut self, state: &mut DaemonState) {
        for undo in self.undo.drain(..).rev() {
            undo(&mut state.tables);
        }
        if let Some(internal) = self.internal_backup.take() {
            state.internal = internal;
        }
    }
}

pub fn change_identity(change: &Change) -> (String, String) {
    use crate::state::ref_id;
    let (kind, id) = match change {
        Change::Agent(v) => (v1::Agent::KIND, ref_id(&v.r#ref)),
        Change::Mission(v) => (v1::Mission::KIND, ref_id(&v.r#ref)),
        Change::Wave(v) => (v1::Wave::KIND, ref_id(&v.r#ref)),
        Change::QueueItem(v) => (v1::QueueItem::KIND, ref_id(&v.r#ref)),
        Change::TranscriptItem(v) => (v1::TranscriptItem::KIND, ref_id(&v.r#ref)),
        Change::OwnerRequest(v) => (v1::OwnerRequest::KIND, ref_id(&v.r#ref)),
        Change::PlanNode(v) => (v1::PlanNode::KIND, v.id.clone()),
        Change::Finding(v) => (v1::Finding::KIND, ref_id(&v.r#ref)),
        Change::Pin(v) => (v1::Pin::KIND, v.agent_id.clone()),
        Change::Account(v) => (v1::Account::KIND, ref_id(&v.r#ref)),
        Change::RouteEvent(v) => (v1::RouteEvent::KIND, ref_id(&v.r#ref)),
        Change::Environment(v) => (v1::Environment::KIND, ref_id(&v.r#ref)),
        Change::Receipt(v) => ("receipts", v.client_request_id.clone()),
        Change::RecoveryBatch(v) => (v1::RecoveryBatch::KIND, v.recovery_id.clone()),
        Change::RecoveryLead(v) => (v1::RecoveryLeadEntry::KIND, v.key()),
        Change::Edge(v) => (v1::Edge::KIND, ref_id(&v.r#ref)),
        Change::QuotaWindow(v) => (v1::QuotaWindow::KIND, ref_id(&v.r#ref)),
        Change::ConnectionRoute(v) => (v1::ConnectionRoute::KIND, ref_id(&v.r#ref)),
        Change::PullRequest(v) => (v1::PullRequest::KIND, ref_id(&v.r#ref)),
        Change::Deleted(r) | Change::Invalidated(r) => return (r.kind.clone(), r.id.clone()),
    };
    (kind.to_owned(), id)
}

pub(crate) struct Writer {
    conn: Connection,
    state: Arc<RwLock<DaemonState>>,
    env: String,
    epoch: String,
    head: u64,
    head_shared: Arc<AtomicU64>,
    events: broadcast::Sender<Arc<CommitBatch>>,
    outbox_notify: Arc<Notify>,
    clock: Arc<dyn crate::clock::Clock>,
}

type Job = Box<dyn FnOnce(&mut Writer) + Send>;

impl Writer {
    pub(crate) fn command(
        &mut self,
        envelope: &CommandEnvelope,
        decide: impl FnOnce(&mut Tx) -> Decision,
    ) -> Result<v1::Receipt, DaemonError> {
        if let Some(receipt) = replay_receipt(&self.conn, &self.env, envelope)? {
            return Ok(receipt);
        }
        let now = self.clock.now();
        let sql = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut guard = self.state.write();
        sql.execute_batch("SAVEPOINT decide")?;
        let mut tx = Tx {
            state: &mut guard,
            sql: &sql,
            now,
            env: &self.env,
            actor: &envelope.actor,
            device: &envelope.device,
            request_id: Some(&envelope.request_id),
            next_cursor: self.head + 1,
            undo: Vec::new(),
            writes: Vec::new(),
            events: Vec::new(),
            settled_receipts: Vec::new(),
            outbox: Vec::new(),
            internal_backup: None,
        };
        let decision = decide(&mut tx);
        let mut staged = tx.into_staged();
        let decision = match decision {
            Ok(accepted) => {
                sql.execute_batch("RELEASE decide")?;
                Ok(accepted)
            }
            Err(rejection) => {
                staged.rollback(&mut guard);
                sql.execute_batch("ROLLBACK TO decide; RELEASE decide")?;
                staged = Staged::default();
                Err(rejection)
            }
        };
        let mut receipt = v1::Receipt {
            client_request_id: envelope.request_id.clone(),
            target: envelope.target.clone(),
            ..Default::default()
        };
        match decision {
            Ok(accepted) => {
                receipt.phase = Some(accepted.phase.unwrap_or(v1::ReceiptPhase::Accepted) as i32);
                receipt.revision = accepted.revision;
                receipt.result = accepted.result;
            }
            Err(rejection) => {
                receipt.phase = Some(v1::ReceiptPhase::Rejected as i32);
                receipt.revision = rejection.issue().current_revision.unwrap_or_default();
                receipt.issue = Some(rejection.into_issue());
            }
        }
        let notify_agent_outbox = staged.outbox.iter().any(|intent| {
            matches!(
                intent.kind.as_str(),
                crate::mission::OUTBOX_KIND_STEER | crate::mission::OUTBOX_KIND_RESTART_AGENT
            )
        });
        let flushed = flush(
            &sql,
            &self.env,
            &self.epoch,
            self.head,
            &mut staged,
            &guard.internal,
            Some(&mut receipt),
            Some(&envelope.request_id),
        )
        .and_then(|batch| {
            sql.execute(
                "INSERT INTO receipts (actor, environment_id, client_request_id, device_id, method, digest, request, receipt, committed_cursor, format_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    envelope.actor,
                    self.env,
                    envelope.request_id,
                    envelope.device,
                    envelope.method,
                    digest_hex(&[envelope.method.as_bytes(), &envelope.request]),
                    envelope.request,
                    receipt.encode_to_vec(),
                    batch.head as i64,
                    RECEIPT_FORMAT_VERSION,
                ],
            )?;
            Ok(batch)
        })
        .and_then(|batch| {
            sql.commit()?;
            Ok(batch)
        });
        match flushed {
            Ok(batch) => {
                drop(guard);
                self.publish(batch);
                if notify_agent_outbox {
                    self.outbox_notify.notify_one();
                }
                Ok(receipt)
            }
            Err(error) => {
                staged.rollback(&mut guard);
                Err(error)
            }
        }
    }

    /// Host-internal write (observations, supervisor transitions, seeding) without a client receipt.
    pub(crate) fn internal<R>(
        &mut self,
        decide: impl FnOnce(&mut Tx) -> Result<R, crate::error::Rejection>,
    ) -> Result<Result<R, crate::error::Rejection>, DaemonError> {
        let now = self.clock.now();
        let sql = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut guard = self.state.write();
        let mut tx = Tx {
            state: &mut guard,
            sql: &sql,
            now,
            env: &self.env,
            actor: "host",
            device: "host",
            request_id: None,
            next_cursor: self.head + 1,
            undo: Vec::new(),
            writes: Vec::new(),
            events: Vec::new(),
            settled_receipts: Vec::new(),
            outbox: Vec::new(),
            internal_backup: None,
        };
        let decision = decide(&mut tx);
        let mut staged = tx.into_staged();
        let value = match decision {
            Ok(value) => value,
            Err(rejection) => {
                staged.rollback(&mut guard);
                drop(sql);
                return Ok(Err(rejection));
            }
        };
        let notify_agent_outbox = staged.outbox.iter().any(|intent| {
            matches!(
                intent.kind.as_str(),
                crate::mission::OUTBOX_KIND_STEER | crate::mission::OUTBOX_KIND_RESTART_AGENT
            )
        });
        let flushed = flush(
            &sql,
            &self.env,
            &self.epoch,
            self.head,
            &mut staged,
            &guard.internal,
            None,
            None,
        )
        .and_then(|batch| {
            sql.commit()?;
            Ok(batch)
        });
        match flushed {
            Ok(batch) => {
                drop(guard);
                self.publish(batch);
                if notify_agent_outbox {
                    self.outbox_notify.notify_one();
                }
                Ok(Ok(value))
            }
            Err(error) => {
                staged.rollback(&mut guard);
                Err(error)
            }
        }
    }

    pub(crate) fn credential_scrub_pending(&self) -> Result<bool, DaemonError> {
        Ok(read_meta(&self.conn, CREDENTIAL_SCRUB_PENDING_KEY)?.as_deref() == Some("1"))
    }

    pub(crate) fn compact_after_scrub(&mut self) -> Result<(), DaemonError> {
        compact_after_scrub_conn(&self.conn)
    }

    fn publish(&mut self, batch: CommitBatch) {
        if batch.events.is_empty() {
            return;
        }
        self.head = batch.head;
        self.head_shared.store(batch.head, Ordering::Release);
        let _ = self.events.send(Arc::new(batch));
    }
}

#[allow(clippy::too_many_arguments)]
fn flush(
    sql: &Connection,
    env: &str,
    epoch: &str,
    head: u64,
    staged: &mut Staged,
    internal: &InternalState,
    receipt: Option<&mut v1::Receipt>,
    request_id: Option<&str>,
) -> Result<CommitBatch, DaemonError> {
    let mut cursor = head;
    let mut events = Vec::with_capacity(staged.events.len() + staged.settled_receipts.len() + 1);
    let mut changes = std::mem::take(&mut staged.events);
    let mut settled_updates: Vec<(String, String, Vec<u8>, u64)> = Vec::new();
    for (actor, mut settled) in staged.settled_receipts.drain(..) {
        let settled_cursor = head + changes.len() as u64 + 1;
        settled.committed_at = Some(v1::Cursor {
            environment_id: env.to_owned(),
            stream_epoch: epoch.to_owned(),
            cursor: settled_cursor,
        });
        let cid = settled.client_request_id.clone();
        let body = settled.encode_to_vec();
        let scope = receipt_scope(&settled);
        changes.push((Change::Receipt(settled), scope));
        settled_updates.push((actor, cid, body, settled_cursor));
    }
    if let Some(receipt) = receipt {
        let receipt_cursor = head + changes.len() as u64 + 1;
        receipt.committed_at = Some(v1::Cursor {
            environment_id: env.to_owned(),
            stream_epoch: epoch.to_owned(),
            cursor: receipt_cursor,
        });
        changes.push((Change::Receipt(receipt.clone()), receipt_scope(receipt)));
    }
    for (change, scope) in changes {
        cursor += 1;
        let (kind, id) = change_identity(&change);
        let event_request_id = match &change {
            Change::Receipt(r) if !r.client_request_id.is_empty() => {
                Some(r.client_request_id.clone())
            }
            _ => request_id.map(str::to_owned),
        };
        let event = v1::Event {
            event_id: format!("{epoch}:{cursor}"),
            client_request_id: event_request_id,
            change: Some(change),
        };
        sql.execute(
            "INSERT INTO event_log (environment_id, stream_epoch, cursor, event_id, aggregate_kind, aggregate_id, client_request_id, body, scope)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                env,
                epoch,
                cursor as i64,
                event.event_id,
                kind,
                id,
                event.client_request_id,
                event.encode_to_vec(),
                scope.encode_to_vec()
            ],
        )?;
        events.push((cursor, event, scope));
    }
    for (actor, cid, body, settled_cursor) in settled_updates {
        if actor.is_empty() {
            sql.execute(
                "UPDATE receipts SET receipt = ?1, committed_cursor = ?2
                 WHERE environment_id = ?3 AND client_request_id = ?4",
                params![body, settled_cursor as i64, env, cid],
            )?;
        } else {
            sql.execute(
                "UPDATE receipts SET receipt = ?1, committed_cursor = ?2
                 WHERE actor = ?3 AND environment_id = ?4 AND client_request_id = ?5",
                params![body, settled_cursor as i64, actor, env, cid],
            )?;
        }
    }
    for write in staged.writes.drain(..) {
        persist_row(sql, &write, cursor)?;
    }
    if staged.internal_backup.is_some() {
        sql.execute(
            "INSERT INTO state_snapshots (key, cursor, body) VALUES (?1, ?2, ?3)
             ON CONFLICT (key) DO UPDATE SET cursor = excluded.cursor, body = excluded.body",
            params![
                INTERNAL_SNAPSHOT_KEY,
                cursor as i64,
                serde_json::to_string(internal)?
            ],
        )?;
    }
    for intent in staged.outbox.drain(..) {
        sql.execute(
            "INSERT OR IGNORE INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![
                intent.key,
                intent.kind,
                intent.target_kind,
                intent.target_id,
                intent.payload,
                cursor as i64
            ],
        )?;
    }
    Ok(CommitBatch {
        events,
        head: cursor,
    })
}

fn persist_row(sql: &Connection, write: &RowWrite, cursor: u64) -> Result<(), DaemonError> {
    match (write.kind, &write.body) {
        ("recovery_batches", Some(body)) => {
            let batch = v1::RecoveryBatch::decode(body.as_slice())?;
            sql.execute(
                "INSERT INTO recovery_batches (recovery_id, revision, body) VALUES (?1, ?2, ?3)
                 ON CONFLICT (recovery_id) DO UPDATE SET revision = excluded.revision, body = excluded.body",
                params![write.key, batch.revision as i64, body],
            )?;
        }
        ("recovery_leads", Some(body)) => {
            let lead = v1::RecoveryLeadEntry::decode(body.as_slice())?;
            sql.execute(
                "INSERT INTO recovery_leads (recovery_id, lead_id, unresolved, body) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (recovery_id, lead_id) DO UPDATE SET unresolved = excluded.unresolved, body = excluded.body",
                params![lead.recovery_id, lead.lead_id, lead.unresolved, body],
            )?;
        }
        ("recovery_batches" | "recovery_leads", None) => {
            return Err(DaemonError::Invalid(
                "recovery records are retained, never deleted".into(),
            ));
        }
        (kind, Some(body)) => {
            sql.execute(
                "INSERT INTO entities (kind, id, body, updated_cursor) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (kind, id) DO UPDATE SET body = excluded.body, updated_cursor = excluded.updated_cursor",
                params![kind, write.key, body, cursor as i64],
            )?;
        }
        (kind, None) => {
            sql.execute(
                "DELETE FROM entities WHERE kind = ?1 AND id = ?2",
                params![kind, write.key],
            )?;
        }
    }
    Ok(())
}

fn replay_receipt(
    conn: &Connection,
    env: &str,
    envelope: &CommandEnvelope,
) -> Result<Option<v1::Receipt>, DaemonError> {
    let row: Option<(String, Vec<u8>, Vec<u8>)> = conn
        .query_row(
            "SELECT method, request, receipt FROM receipts WHERE actor = ?1 AND environment_id = ?2 AND client_request_id = ?3",
            params![envelope.actor, env, envelope.request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((method, request, receipt)) = row else {
        return Ok(None);
    };
    if method == envelope.method && request == envelope.request {
        return Ok(Some(v1::Receipt::decode(receipt.as_slice())?));
    }
    Ok(Some(v1::Receipt {
        client_request_id: envelope.request_id.clone(),
        target: envelope.target.clone(),
        phase: Some(v1::ReceiptPhase::Rejected as i32),
        issue: Some(issue(v1::IssueCode::IdempotencyConflict).into_issue()),
        ..Default::default()
    }))
}

pub const CREDENTIAL_VERIFIER_VERSION: u32 = 1;
pub const RECEIPT_FORMAT_VERSION: i64 = 1;
pub const CREDENTIAL_SCRUB_PENDING_KEY: &str = "credential_scrub_pending";

pub(crate) fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>, DaemonError> {
    conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(DaemonError::from)
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), DaemonError> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn compact_after_scrub_conn(conn: &Connection) -> Result<(), DaemonError> {
    conn.execute_batch("VACUUM;")?;
    let (busy, log, checkpointed): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    if busy != 0 || log < 0 || checkpointed < 0 || log != checkpointed {
        return Err(DaemonError::Invalid(format!(
            "wal_checkpoint(TRUNCATE) incomplete (busy={busy}, log={log}, checkpointed={checkpointed})"
        )));
    }
    set_meta(conn, CREDENTIAL_SCRUB_PENDING_KEY, "0")?;
    Ok(())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn redacted_verifier_hex(public_key: &str) -> Option<&str> {
    public_key
        .strip_prefix("sha256:")
        .filter(|hex| is_sha256_hex(hex))
}

fn legacy_sha256_hex(raw_key: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(raw_key.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Idempotently scrubs unredacted pairing receipts and upgrades or invalidates legacy verifiers.
pub(crate) fn scrub_legacy_pairing_credentials(
    tx: &mut Tx,
) -> Result<bool, crate::error::Rejection> {
    use std::collections::{BTreeMap, BTreeSet};

    struct PairingReceiptRow {
        actor: String,
        env: String,
        request_id: String,
        method: String,
        request_bytes: Vec<u8>,
        receipt_bytes: Vec<u8>,
        format_version: i64,
    }

    let rows: Vec<PairingReceiptRow> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT actor, environment_id, client_request_id, method, request, receipt, format_version
                 FROM receipts
                 WHERE method IN ('PairDeviceRequest', 'BeginPairingRequest')
                 ORDER BY committed_cursor ASC",
            )
            .map_err(|_| issue(v1::IssueCode::Unsupported))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok(PairingReceiptRow {
                    actor: row.get(0)?,
                    env: row.get(1)?,
                    request_id: row.get(2)?,
                    method: row.get(3)?,
                    request_bytes: row.get(4)?,
                    receipt_bytes: row.get(5)?,
                    format_version: row.get(6)?,
                })
            })
            .map_err(|_| issue(v1::IssueCode::Unsupported))?;
        mapped
            .collect::<Result<_, _>>()
            .map_err(|_| issue(v1::IssueCode::Unsupported))?
    };

    let mut scrubbed = false;
    let mut recovered: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut confirmed_canonical: BTreeMap<String, String> = BTreeMap::new();

    for PairingReceiptRow {
        actor,
        env,
        request_id,
        method,
        request_bytes,
        receipt_bytes,
        format_version,
    } in rows
    {
        let accepted = v1::Receipt::decode(receipt_bytes.as_slice())
            .map(|r| r.phase != Some(v1::ReceiptPhase::Rejected as i32))
            .unwrap_or(false);
        if format_version >= RECEIPT_FORMAT_VERSION {
            if method == "PairDeviceRequest"
                && accepted
                && let Ok(req) = v1::PairDeviceRequest::decode(request_bytes.as_slice())
                && let Some(identity) = req.identity.as_ref()
                && let Some(hex) = redacted_verifier_hex(&identity.public_key)
            {
                confirmed_canonical.insert(identity.device_id.clone(), hex.to_owned());
            }
            continue;
        }
        match method.as_str() {
            "PairDeviceRequest" => {
                let mut req = v1::PairDeviceRequest::decode(request_bytes.as_slice())
                    .map_err(|_| crate::error::invalid())?;
                let Some(identity) = req.identity.as_mut().filter(|i| !i.public_key.is_empty())
                else {
                    tx.sql
                        .execute(
                            "UPDATE receipts SET format_version = ?1
                             WHERE actor = ?2 AND environment_id = ?3 AND client_request_id = ?4",
                            params![RECEIPT_FORMAT_VERSION, actor, env, request_id],
                        )
                        .map_err(|_| issue(v1::IssueCode::Unsupported))?;
                    continue;
                };
                let raw_key = identity.public_key.clone();
                let device_id = identity.device_id.clone();
                let stored_verifier = tx
                    .internal_ref()
                    .device_credentials
                    .get(&device_id)
                    .cloned();
                if let Some(hex) = redacted_verifier_hex(&raw_key)
                    && stored_verifier.as_deref() == Some(hex)
                {
                    tx.sql
                        .execute(
                            "UPDATE receipts SET format_version = ?1
                             WHERE actor = ?2 AND environment_id = ?3 AND client_request_id = ?4",
                            params![RECEIPT_FORMAT_VERSION, actor, env, request_id],
                        )
                        .map_err(|_| issue(v1::IssueCode::Unsupported))?;
                    if accepted {
                        confirmed_canonical.insert(device_id, hex.to_owned());
                    }
                    continue;
                }
                let canonical = crate::daemon::credential_digest(&device_id, &raw_key);
                identity.public_key = format!("sha256:{canonical}");
                let redacted_bytes = req.encode_to_vec();
                let digest = digest_hex(&[method.as_bytes(), &redacted_bytes]);
                tx.sql
                    .execute(
                        "UPDATE receipts SET request = ?1, digest = ?2, format_version = ?3
                         WHERE actor = ?4 AND environment_id = ?5 AND client_request_id = ?6",
                        params![
                            redacted_bytes,
                            digest,
                            RECEIPT_FORMAT_VERSION,
                            actor,
                            env,
                            request_id
                        ],
                    )
                    .map_err(|_| issue(v1::IssueCode::Unsupported))?;
                scrubbed = true;
                if accepted {
                    recovered.insert(device_id, (raw_key, canonical));
                }
            }
            "BeginPairingRequest" => {
                let mut req = v1::BeginPairingRequest::decode(request_bytes.as_slice())
                    .map_err(|_| crate::error::invalid())?;
                let Some(identity) = req.identity.as_mut().filter(|i| !i.public_key.is_empty())
                else {
                    tx.sql
                        .execute(
                            "UPDATE receipts SET format_version = ?1
                             WHERE actor = ?2 AND environment_id = ?3 AND client_request_id = ?4",
                            params![RECEIPT_FORMAT_VERSION, actor, env, request_id],
                        )
                        .map_err(|_| issue(v1::IssueCode::Unsupported))?;
                    continue;
                };
                let stored_verifier = tx
                    .internal_ref()
                    .device_credentials
                    .get(&identity.device_id)
                    .cloned();
                if let Some(hex) = redacted_verifier_hex(&identity.public_key)
                    && stored_verifier.as_deref() == Some(hex)
                {
                    tx.sql
                        .execute(
                            "UPDATE receipts SET format_version = ?1
                             WHERE actor = ?2 AND environment_id = ?3 AND client_request_id = ?4",
                            params![RECEIPT_FORMAT_VERSION, actor, env, request_id],
                        )
                        .map_err(|_| issue(v1::IssueCode::Unsupported))?;
                    continue;
                }
                let canonical =
                    crate::daemon::credential_digest(&identity.device_id, &identity.public_key);
                identity.public_key = format!("sha256:{canonical}");
                let redacted_bytes = req.encode_to_vec();
                let digest = digest_hex(&[method.as_bytes(), &redacted_bytes]);
                tx.sql
                    .execute(
                        "UPDATE receipts SET request = ?1, digest = ?2, format_version = ?3
                         WHERE actor = ?4 AND environment_id = ?5 AND client_request_id = ?6",
                        params![
                            redacted_bytes,
                            digest,
                            RECEIPT_FORMAT_VERSION,
                            actor,
                            env,
                            request_id
                        ],
                    )
                    .map_err(|_| issue(v1::IssueCode::Unsupported))?;
                scrubbed = true;
            }
            _ => {}
        }
    }

    let mut upgraded: BTreeSet<String> = BTreeSet::new();
    for (device_id, (raw_key, canonical)) in &recovered {
        let stored = tx.internal_ref().device_credentials.get(device_id).cloned();
        let legacy = legacy_sha256_hex(raw_key);
        let upgrade_needed = match stored.as_deref() {
            Some(existing) if existing == canonical => {
                upgraded.insert(device_id.clone());
                if tx
                    .internal_ref()
                    .devices_requiring_repair
                    .contains(device_id)
                {
                    tx.internal().devices_requiring_repair.remove(device_id);
                }
                false
            }
            Some(existing) if existing == legacy || existing == raw_key => true,
            None => tx.get::<v1::Device>(device_id).is_some(),
            Some(_) => false,
        };
        if upgrade_needed {
            let internal = tx.internal();
            internal
                .device_credentials
                .insert(device_id.clone(), canonical.clone());
            internal.devices_requiring_repair.remove(device_id);
            upgraded.insert(device_id.clone());
            scrubbed = true;
        }
    }

    let legacy_schema = tx.internal_ref().credential_verifier_version < CREDENTIAL_VERIFIER_VERSION;
    let seeded_atlas = tx.internal_ref().seeded_atlas;
    let unrecoverable: Vec<String> = tx
        .internal_ref()
        .device_credentials
        .iter()
        .filter_map(|(device_id, stored)| {
            if upgraded.contains(device_id) {
                return None;
            }
            if !is_sha256_hex(stored) {
                return Some(device_id.clone());
            }
            if !legacy_schema {
                return None;
            }
            let confirmed_by_receipt = confirmed_canonical
                .get(device_id)
                .is_some_and(|hex| hex == stored);
            let confirmed_atlas = seeded_atlas
                && stored
                    == &crate::daemon::credential_digest(
                        device_id,
                        &format!("atlas-credential-{device_id}"),
                    );
            (!confirmed_by_receipt && !confirmed_atlas).then(|| device_id.clone())
        })
        .collect();

    for device_id in unrecoverable {
        let active_device = tx
            .get::<v1::Device>(&device_id)
            .is_some_and(|device| !device.revoked);
        let internal = tx.internal();
        internal.device_credentials.remove(&device_id);
        if active_device {
            internal.devices_requiring_repair.insert(device_id);
        }
        scrubbed = true;
    }

    if legacy_schema {
        let missing_creds: Vec<String> = tx
            .rows::<v1::Device>()
            .iter()
            .filter(|(id, device)| {
                !device.revoked && !tx.internal_ref().device_credentials.contains_key(*id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let internal = tx.internal();
        for device_id in missing_creds {
            internal.devices_requiring_repair.insert(device_id);
        }
        internal.credential_verifier_version = CREDENTIAL_VERIFIER_VERSION;
    }

    if scrubbed {
        set_meta(tx.sql, CREDENTIAL_SCRUB_PENDING_KEY, "1")
            .map_err(|_| issue(v1::IssueCode::Unsupported))?;
    }

    Ok(scrubbed)
}

fn configure(conn: &Connection) -> Result<(), DaemonError> {
    let mode: String =
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(DaemonError::Invalid(format!(
            "SQLite refused WAL journal mode ({mode})"
        )));
    }
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), DaemonError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, checksum TEXT NOT NULL, applied_at TEXT NOT NULL)",
    )?;
    for (version, sql) in MIGRATIONS {
        let shipped = digest_hex(&[sql.as_bytes()]);
        let recorded: Option<String> = conn
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version = ?1",
                params![version],
                |row| row.get(0),
            )
            .optional()?;
        match recorded {
            Some(recorded) if recorded != shipped => {
                return Err(DaemonError::MigrationChecksum {
                    version: *version,
                    recorded,
                    shipped,
                });
            }
            Some(_) => {}
            None => {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute_batch(sql)?;
                tx.execute(
                    "INSERT INTO schema_migrations (version, checksum, applied_at) VALUES (?1, ?2, ?3)",
                    params![version, shipped, Utc::now().to_rfc3339()],
                )?;
                tx.commit()?;
            }
        }
    }
    Ok(())
}

fn load_state(conn: &Connection) -> Result<DaemonState, DaemonError> {
    let mut state = DaemonState::default();
    {
        let mut stmt = conn.prepare("SELECT kind, body FROM entities ORDER BY kind, id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let kind: String = row.get(0)?;
            let body: Vec<u8> = row.get(1)?;
            state.tables.load_row(&kind, &body)?;
        }
    }
    {
        let mut stmt = conn.prepare("SELECT body FROM recovery_batches ORDER BY recovery_id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let body: Vec<u8> = row.get(0)?;
            state.tables.load_row("recovery_batches", &body)?;
        }
    }
    {
        let mut stmt =
            conn.prepare("SELECT body FROM recovery_leads ORDER BY recovery_id, lead_id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let body: Vec<u8> = row.get(0)?;
            state.tables.load_row("recovery_leads", &body)?;
        }
    }
    let internal: Option<String> = conn
        .query_row(
            "SELECT body FROM state_snapshots WHERE key = ?1",
            params![INTERNAL_SNAPSHOT_KEY],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(body) = internal {
        state.internal = serde_json::from_str(&body)?;
    }
    Ok(state)
}

struct WriterMailbox {
    /// Holds admitted jobs alongside their bounded semaphore permits plus the shutdown flag.
    queue: StdMutex<(VecDeque<(Job, OwnedSemaphorePermit)>, bool)>,
    wake: Condvar,
}

pub(crate) struct Store {
    pub env: String,
    pub epoch: String,
    pub path: PathBuf,
    pub state: Arc<RwLock<DaemonState>>,
    pub events: broadcast::Sender<Arc<CommitBatch>>,
    head: Arc<AtomicU64>,
    permits: Arc<Semaphore>,
    mailbox: Arc<WriterMailbox>,
    reader: Arc<Mutex<Connection>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

pub(crate) struct OpenOptions<'a> {
    pub state_dir: &'a Path,
    pub environment_id: Option<&'a str>,
    pub clock: Arc<dyn crate::clock::Clock>,
    pub outbox_notify: Arc<Notify>,
}

impl Store {
    /// Opens (or creates) the state database, checks migrations and machine identity, loads the
    /// projection and lets `prepare` run synchronous host writes (recovery, seeding) before serving.
    pub(crate) fn open(
        options: OpenOptions<'_>,
        prepare: impl FnOnce(&mut Writer) -> Result<(), DaemonError>,
    ) -> Result<Self, DaemonError> {
        std::fs::create_dir_all(options.state_dir)?;
        let path = options.state_dir.join(DATABASE_FILE);
        let mut conn = Connection::open(&path)?;
        configure(&conn)?;
        migrate(&mut conn)?;
        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT environment_id, stream_epoch FROM environment WHERE singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (env, epoch) = match existing {
            Some((found, epoch)) => {
                if let Some(expected) = options.environment_id
                    && expected != found
                {
                    return Err(DaemonError::IdentityMismatch {
                        expected: expected.to_owned(),
                        found,
                    });
                }
                (found, epoch)
            }
            None => {
                let env = options
                    .environment_id
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("env-{}", uuid::Uuid::now_v7()));
                let epoch = uuid::Uuid::now_v7().to_string();
                conn.execute(
                    "INSERT INTO environment (singleton, environment_id, stream_epoch, created_at) VALUES (1, ?1, ?2, ?3)",
                    params![env, epoch, Utc::now().to_rfc3339()],
                )?;
                (env, epoch)
            }
        };
        let head: i64 = conn.query_row(
            "SELECT COALESCE(MAX(cursor), 0) FROM event_log WHERE environment_id = ?1 AND stream_epoch = ?2",
            params![env, epoch],
            |row| row.get(0),
        )?;
        let head = head as u64;
        let state = Arc::new(RwLock::new(load_state(&conn)?));
        let head_shared = Arc::new(AtomicU64::new(head));
        let (events, _) = broadcast::channel(EVENT_FANOUT_DEPTH);
        let mut writer = Writer {
            conn,
            state: state.clone(),
            env: env.clone(),
            epoch: epoch.clone(),
            head,
            head_shared: head_shared.clone(),
            events: events.clone(),
            outbox_notify: options.outbox_notify,
            clock: options.clock,
        };
        prepare(&mut writer)?;

        let reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        reader.busy_timeout(std::time::Duration::from_secs(5))?;

        let permits = Arc::new(Semaphore::new(MAILBOX_DEPTH));
        let mailbox = Arc::new(WriterMailbox {
            queue: StdMutex::new((VecDeque::with_capacity(MAILBOX_DEPTH), false)),
            wake: Condvar::new(),
        });
        let worker_mailbox = mailbox.clone();
        let thread = std::thread::Builder::new()
            .name(format!("akortd-writer-{env}"))
            .spawn(move || {
                loop {
                    let next = {
                        let mut state = worker_mailbox
                            .queue
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        while state.0.is_empty() && !state.1 {
                            state = worker_mailbox
                                .wake
                                .wait(state)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                        match state.0.pop_front() {
                            Some(entry) => entry,
                            None => break,
                        }
                    };
                    let (job, _permit) = next;
                    job(&mut writer);
                }
            })?;
        Ok(Self {
            env,
            epoch,
            path,
            state,
            events,
            head: head_shared,
            permits,
            mailbox,
            reader: Arc::new(Mutex::new(reader)),
            thread: Mutex::new(Some(thread)),
        })
    }

    pub fn head(&self) -> u64 {
        self.head.load(Ordering::Acquire)
    }

    pub async fn run<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Writer) -> R + Send + 'static,
    ) -> Result<R, DaemonError> {
        let permit = self
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| DaemonError::WriterStopped)?;
        let (reply, response) = oneshot::channel();
        {
            let mut state = self
                .mailbox
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.1 {
                return Err(DaemonError::WriterStopped);
            }
            state.0.push_back((
                Box::new(move |writer: &mut Writer| {
                    let _ = reply.send(job(writer));
                }),
                permit,
            ));
            self.mailbox.wake.notify_one();
        }
        response.await.map_err(|_| DaemonError::WriterStopped)
    }

    pub async fn read_sql<R: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Result<R, DaemonError> + Send + 'static,
    ) -> Result<R, DaemonError> {
        let reader = self.reader.clone();
        tokio::task::spawn_blocking(move || {
            let conn = reader.lock();
            read(&conn)
        })
        .await
        .map_err(|error| DaemonError::Invalid(format!("reader task failed: {error}")))?
    }

    /// Stops accepting new jobs and drains every already-admitted job before exiting; idempotent.
    pub fn shutdown(&self) {
        self.permits.close();
        {
            let mut state = self
                .mailbox
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.1 = true;
            self.mailbox.wake.notify_all();
        }
        if let Some(thread) = self.thread.lock().take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Runs a decision against a detached projection backed by a throwaway in-memory ledger.
pub(crate) fn run_detached<R>(
    state: &mut DaemonState,
    env: &str,
    now: DateTime<Utc>,
    decide: impl FnOnce(&mut Tx) -> Result<R, crate::error::Rejection>,
) -> Result<Result<R, crate::error::Rejection>, DaemonError> {
    let mut conn = Connection::open_in_memory()?;
    migrate(&mut conn)?;
    let mut tx = Tx {
        state,
        sql: &conn,
        now,
        env,
        actor: "host",
        device: "host",
        request_id: None,
        next_cursor: 1,
        undo: Vec::new(),
        writes: Vec::new(),
        events: Vec::new(),
        settled_receipts: Vec::new(),
        outbox: Vec::new(),
        internal_backup: None,
    };
    let result = decide(&mut tx);
    let mut staged = tx.into_staged();
    if result.is_err() {
        staged.rollback(state);
    }
    Ok(result)
}

pub fn lookup_receipt(
    conn: &Connection,
    actor: &str,
    env: &str,
    request_id: &str,
) -> Result<Option<v1::Receipt>, DaemonError> {
    let body: Option<Vec<u8>> = conn
        .query_row(
            "SELECT receipt FROM receipts WHERE actor = ?1 AND environment_id = ?2 AND client_request_id = ?3",
            params![actor, env, request_id],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| v1::Receipt::decode(body.as_slice()).map_err(DaemonError::from))
        .transpose()
}

pub fn read_events(
    conn: &Connection,
    env: &str,
    epoch: &str,
    after: u64,
    through: u64,
    limit: usize,
) -> Result<Vec<(u64, v1::Event, Option<EventScope>)>, DaemonError> {
    let mut stmt = conn.prepare(
        "SELECT cursor, body, scope FROM event_log WHERE environment_id = ?1 AND stream_epoch = ?2 AND cursor > ?3 AND cursor <= ?4 ORDER BY cursor LIMIT ?5",
    )?;
    let mut rows = stmt.query(params![
        env,
        epoch,
        after as i64,
        through as i64,
        limit as i64
    ])?;
    let mut events = Vec::new();
    while let Some(row) = rows.next()? {
        let cursor: i64 = row.get(0)?;
        let body: Vec<u8> = row.get(1)?;
        let scope: Option<Vec<u8>> = row.get(2)?;
        let scope = scope
            .map(|bytes| EventScope::decode(bytes.as_slice()))
            .transpose()?;
        events.push((cursor as u64, v1::Event::decode(body.as_slice())?, scope));
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_wal_checkpoint_keeps_credential_scrub_pending() {
        let dir = std::env::temp_dir().join(format!("akort-scrub-busy-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join(DATABASE_FILE);

        let mut writer = Connection::open(&path).expect("open writer");
        configure(&writer).expect("configure");
        writer
            .busy_timeout(std::time::Duration::from_millis(50))
            .expect("short busy timeout");
        migrate(&mut writer).expect("migrate");
        set_meta(&writer, CREDENTIAL_SCRUB_PENDING_KEY, "1").expect("mark scrub pending");

        let reader = Connection::open(&path).expect("open reader");
        reader
            .execute_batch("BEGIN; SELECT value FROM meta;")
            .expect("hold wal read snapshot");

        let err = compact_after_scrub_conn(&writer)
            .expect_err("blocked wal_checkpoint(TRUNCATE) must fail");
        assert!(
            err.to_string().contains("busy=1"),
            "expected busy=1 from wal_checkpoint(TRUNCATE), got: {err}"
        );
        assert_eq!(
            read_meta(&writer, CREDENTIAL_SCRUB_PENDING_KEY).expect("read meta"),
            Some("1".to_owned()),
            "blocked checkpoint must keep credential_scrub_pending='1'"
        );

        reader.execute_batch("COMMIT;").expect("release snapshot");
        drop(reader);

        compact_after_scrub_conn(&writer).expect("retry succeeds once reader closes");
        assert_eq!(
            read_meta(&writer, CREDENTIAL_SCRUB_PENDING_KEY).expect("read meta"),
            Some("0".to_owned()),
            "verified checkpoint clears credential_scrub_pending='0'"
        );

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn writer_mailbox_is_bounded_and_drains_admitted_jobs_on_shutdown() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir =
            std::env::temp_dir().join(format!("akort-mailbox-drain-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let store = Arc::new(
            Store::open(
                OpenOptions {
                    state_dir: &dir,
                    environment_id: Some("env-test"),
                    clock: Arc::new(crate::clock::SystemClock),
                    outbox_notify: Arc::new(Notify::new()),
                },
                |_| Ok(()),
            )
            .expect("open store"),
        );
        assert_eq!(store.permits.available_permits(), MAILBOX_DEPTH);

        let completed = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = oneshot::channel::<()>();

        // Submit the blocking job through Store::run so subsequent Store::run calls queue behind it.
        let gate_done = completed.clone();
        let store_first = store.clone();
        let first_task = tokio::spawn(async move {
            store_first
                .run(move |_writer| {
                    let _ = started_tx.send(());
                    let _ = gate_rx.recv();
                    gate_done.fetch_add(1, Ordering::AcqRel);
                    Ok::<_, DaemonError>(())
                })
                .await
        });
        started_rx.await.expect("writer picked up first job");

        let mut queued_tasks = Vec::new();
        for _ in 0..8 {
            let store_q = store.clone();
            let done = completed.clone();
            queued_tasks.push(tokio::spawn(async move {
                store_q
                    .run(move |_writer| {
                        done.fetch_add(1, Ordering::AcqRel);
                        Ok::<_, DaemonError>(())
                    })
                    .await
            }));
        }
        // Wait until all 8 queued Store::run calls have acquired bounded mailbox permits.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while store.permits.available_permits() != MAILBOX_DEPTH - 9 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("all 8 queued jobs admitted into bounded mailbox");

        let store_for_shutdown = store.clone();
        let shutdown_thread = std::thread::spawn(move || {
            store_for_shutdown.shutdown();
        });
        // Confirm shutdown has closed admission BEFORE unblocking the writer thread.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !store.permits.is_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("shutdown closes mailbox admission");

        let rejected_mid_drain = store.run(|_| Ok::<_, DaemonError>(())).await;
        assert!(matches!(
            rejected_mid_drain,
            Err(DaemonError::WriterStopped)
        ));

        // Unblock the writer: shutdown must drain all 8 already-admitted jobs before joining.
        gate_tx.send(()).expect("unblock writer");
        shutdown_thread.join().expect("shutdown finishes");

        assert_eq!(completed.load(Ordering::Acquire), 9);
        assert!(first_task.await.expect("join first").is_ok());
        for task in queued_tasks {
            assert!(task.await.expect("join queued").is_ok());
        }
        let rejected = store.run(|_| Ok::<_, DaemonError>(())).await;
        assert!(matches!(rejected, Err(DaemonError::WriterStopped)));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
