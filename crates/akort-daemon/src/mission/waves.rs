//! Wave membership, sealing and the once-per-generation barrier that wakes the parent.

use akort_proto::v1;
use akort_proto::v1::{AgentState, IssueCode};
use rusqlite::{OptionalExtension, params};
use sha2::Digest;

use super::{AgentOutboxPayload, OUTBOX_KIND_SEND, bump, encode_intent, pause_phase};
use crate::clock::ts;
use crate::error::{Rejection, invalid, issue, not_found, revision_conflict};
use crate::state::{AgentMeta, InboxClaim, SystemWake, WaveMeta, agent_state, ref_id};
use crate::storage::{Accepted, Decision, Tx};

const RESULTS_CHUNK_BYTES: usize = 64 * 1024;

/// A wave placement must name an open wave opened under the spawning parent, at the expected generation.
pub(crate) fn validate_placement(
    tx: &Tx,
    request: &v1::SpawnRequest,
) -> Result<(), crate::error::Rejection> {
    let Some(wave_id) = &request.wave_id else {
        return Ok(());
    };
    let wave = tx.get::<v1::Wave>(wave_id).ok_or_else(not_found)?;
    if wave.parent_id != request.parent_id {
        return Err(issue(IssueCode::PermissionDenied));
    }
    if request
        .expected_wave_generation
        .is_some_and(|expected| expected != wave.generation)
    {
        return Err(revision_conflict(wave.generation));
    }
    if wave.sealed || at_capacity(tx.internal_ref().wave_meta.get(wave_id)) {
        return Err(issue(IssueCode::GateBlocked));
    }
    Ok(())
}

fn at_capacity(meta: Option<&WaveMeta>) -> bool {
    meta.is_some_and(|m| m.expected_count.is_some_and(|n| m.member_count >= n))
}

/// `OpenWave`: a fresh UUIDv7 wave under the caller or a descendant, armed when `expected_count` is set.
/// An empty `wave_id` is minted here so a replayed request stays byte-identical.
pub fn open_wave(tx: &mut Tx, request: &v1::OpenWaveRequest) -> Decision {
    let minted = request.wave_id.is_empty().then(|| {
        let at = uuid::Timestamp::from_unix(
            uuid::NoContext,
            tx.now.timestamp().max(0) as u64,
            tx.now.timestamp_subsec_nanos(),
        );
        uuid::Uuid::new_v7(at).to_string()
    });
    let wave_id = minted.as_deref().unwrap_or(&request.wave_id);
    let is_v7 = uuid::Uuid::parse_str(wave_id).is_ok_and(|id| id.get_version_num() == 7);
    if !is_v7 || request.expected_count == Some(0) {
        return Err(invalid());
    }
    if tx.get::<v1::Wave>(wave_id).is_some() || tx.internal_ref().wave_meta.contains_key(wave_id) {
        return Err(issue(IssueCode::RevisionConflict));
    }
    let rule = optional_enum::<v1::WaveRule>(request.rule)?.unwrap_or(v1::WaveRule::All);
    let policy = optional_enum::<v1::WaveFailurePolicy>(request.failure_policy)?
        .unwrap_or(v1::WaveFailurePolicy::FailFast);
    if tx.get::<v1::Agent>(&request.parent_id).is_none() {
        return Err(not_found());
    }
    let caller_is_agent = tx.get::<v1::Agent>(tx.actor).is_some();
    if caller_is_agent
        && !crate::authz::is_same_or_descendant(tx.state(), tx.actor, &request.parent_id)
    {
        return Err(issue(IssueCode::PermissionDenied));
    }
    let wave = v1::Wave {
        r#ref: Some(tx.make_ref("waves", wave_id, 1)),
        parent_id: request.parent_id.clone(),
        generation: 1,
        rule: Some(rule as i32),
        members_ref: Some(tx.make_ref("wave_members", wave_id, 1)),
        finished_count: 0,
        required_count: request.expected_count.unwrap_or_default(),
        wake_receipt: None,
        sealed: false,
        failure_policy: Some(policy as i32),
    };
    let result = wave.r#ref.clone();
    tx.put(wave);
    tx.internal().wave_meta.insert(
        wave_id.to_owned(),
        WaveMeta {
            armed: request.expected_count.is_some(),
            expected_count: request.expected_count,
            ..Default::default()
        },
    );
    Ok(Accepted::completed(1, result))
}

fn optional_enum<E: TryFrom<i32>>(raw: Option<i32>) -> Result<Option<E>, Rejection> {
    raw.map(|v| E::try_from(v).map_err(|_| invalid()))
        .transpose()
}

/// `SealWave`: CAS on `expected_generation`, fixes `required_count` and evaluates the barrier.
pub fn seal_wave(tx: &mut Tx, request: &v1::SealWaveRequest) -> Decision {
    let wave = tx
        .get::<v1::Wave>(&request.wave_id)
        .cloned()
        .ok_or_else(not_found)?;
    if wave.generation != request.expected_generation {
        return Err(revision_conflict(wave.generation));
    }
    if wave.sealed {
        return Err(issue(IssueCode::GateBlocked));
    }
    let member_count = tx
        .internal_ref()
        .wave_meta
        .get(&request.wave_id)
        .map_or(0, |m| m.member_count);
    if member_count == 0 {
        return Err(invalid());
    }
    let sealed = seal(tx, wave, member_count);
    evaluate_barrier(tx, &request.wave_id)?;
    Ok(Accepted::completed(sealed.generation, sealed.r#ref))
}

/// Locks `required_count`, arms and bumps the generation; the caller evaluates the barrier.
fn seal(tx: &mut Tx, mut wave: v1::Wave, required_count: u64) -> v1::Wave {
    let wave_id = ref_id(&wave.r#ref);
    wave.required_count = required_count;
    wave.sealed = true;
    wave.generation += 1;
    bump(&mut wave.r#ref);
    tx.put(wave.clone());
    tx.internal().wave_meta.entry(wave_id).or_default().armed = true;
    wave
}

/// `set_agent_state` hook on Done/Failed/Stopped: evaluates the member's wave barrier.
pub fn on_member_terminal(tx: &mut Tx, agent_id: &str) -> Result<(), Rejection> {
    let Some(wave_id) = tx
        .get::<v1::Agent>(agent_id)
        .and_then(|agent| agent.wave_id.clone())
    else {
        return Ok(());
    };
    evaluate_barrier(tx, &wave_id)
}

/// Resume/restart hook: re-evaluates a parent's sealed waves, then delivers any held inbox regardless of backoff.
pub fn on_parent_resumed(tx: &mut Tx, agent_id: &str) -> Result<(), Rejection> {
    if !wake_deliverable(tx, agent_id) {
        return Ok(());
    }
    if is_parent(tx, agent_id) {
        for wave_id in parent_waves(tx, agent_id) {
            evaluate_barrier(tx, &wave_id)?;
        }
    }
    schedule_carrier(tx, agent_id, Trigger::Resume)
}

fn is_parent(tx: &Tx, agent_id: &str) -> bool {
    tx.get::<v1::Agent>(agent_id)
        .is_some_and(|agent| agent.child_count > 0)
}

fn parent_waves(tx: &Tx, parent: &str) -> Vec<String> {
    tx.rows::<v1::Wave>()
        .iter()
        .filter(|(_, wave)| wave.parent_id == parent)
        .map(|(id, _)| id.clone())
        .collect()
}

/// Spawn-tx hook: the only `member_count` writer; auto-seals at `expected_count`, rejects over capacity.
pub fn on_member_spawned(tx: &mut Tx, wave_id: &str, _agent_id: &str) -> Result<(), Rejection> {
    let wave = tx.get::<v1::Wave>(wave_id).cloned().ok_or_else(not_found)?;
    let meta = tx
        .internal_ref()
        .wave_meta
        .get(wave_id)
        .cloned()
        .unwrap_or_default();
    if wave.sealed || meta.retired || at_capacity(Some(&meta)) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let member_count = meta.member_count + 1;
    tx.internal()
        .wave_meta
        .entry(wave_id.to_owned())
        .or_default()
        .member_count = member_count;
    if meta.armed && meta.expected_count == Some(member_count) {
        seal(tx, wave, member_count);
        evaluate_barrier(tx, wave_id)?;
    }
    Ok(())
}

struct MemberResult {
    agent_id: String,
    state: Option<AgentState>,
    excused: bool,
    thread_id: String,
    turn_id: String,
}

/// Fires a sealed wave's barrier at most once per `(parent, wave, generation)` under its failure policy.
fn evaluate_barrier(tx: &mut Tx, wave_id: &str) -> Result<(), Rejection> {
    let Some(mut wave) = tx.get::<v1::Wave>(wave_id).cloned() else {
        return Ok(());
    };
    let members = wave_members(tx, wave_id);
    let finished = members.iter().filter(|m| is_terminal(m.state)).count() as u64;
    if finished != wave.finished_count {
        wave.finished_count = finished;
        bump(&mut wave.r#ref);
        tx.put(wave.clone());
    }
    if !wave.sealed || wave.wake_receipt.is_some() {
        return Ok(());
    }
    let Some(outcome) = barrier_outcome(&wave, &members) else {
        return Ok(());
    };
    // Agents are never deleted, so a missing parent is corrupt state, not a parked wake.
    tx.get::<v1::Agent>(&wave.parent_id).ok_or_else(not_found)?;
    let results_ref = write_child_results(tx, &wave, outcome, &members);
    let receipt = v1::Receipt {
        client_request_id: format!("wave-wake:{wave_id}:{}", wave.generation),
        phase: Some(v1::ReceiptPhase::Completed as i32),
        revision: wave.generation,
        result: Some(results_ref.clone()),
        ..Default::default()
    };
    wave.wake_receipt = Some(receipt);
    bump(&mut wave.r#ref);
    tx.put(wave.clone());
    let parent = wave.parent_id.clone();
    tx.internal()
        .wave_meta
        .entry(wave_id.to_owned())
        .or_default()
        .retired = true;
    enqueue_system_wake(
        tx,
        &parent,
        &format!("wave_wake:{wave_id}:{}", wave.generation),
        format!(
            "Wave {wave_id} finished (generation {}). Child results: artifact {}.",
            wave.generation, results_ref.id
        ),
        Some(results_ref),
    )?;
    super::control::nudge_unmet(tx, &parent)?;
    Ok(())
}

fn is_terminal(state: Option<AgentState>) -> bool {
    matches!(
        state,
        Some(AgentState::Done | AgentState::Failed | AgentState::Stopped)
    )
}

/// `None` keeps waiting; otherwise the outcome label recorded with the child results.
fn barrier_outcome(wave: &v1::Wave, members: &[MemberResult]) -> Option<&'static str> {
    let rule = wave
        .rule
        .and_then(|r| v1::WaveRule::try_from(r).ok())
        .unwrap_or(v1::WaveRule::All);
    let policy = wave
        .failure_policy
        .and_then(|p| v1::WaveFailurePolicy::try_from(p).ok())
        .unwrap_or(v1::WaveFailurePolicy::FailFast);
    let required = wave.required_count.max(1);
    let threshold = match rule {
        v1::WaveRule::All => required,
        v1::WaveRule::Any => 1,
        v1::WaveRule::Quorum => required / 2 + 1,
    };
    let count =
        |pred: &dyn Fn(&MemberResult) -> bool| members.iter().filter(|m| pred(m)).count() as u64;
    let done = count(&|m| m.state == Some(AgentState::Done));
    let failed = count(&|m| m.state == Some(AgentState::Failed));
    let unexcused =
        count(&|m| matches!(m.state, Some(AgentState::Failed | AgentState::Stopped)) && !m.excused);
    let all_terminal =
        members.len() as u64 >= required && members.iter().all(|m| is_terminal(m.state));
    match policy {
        v1::WaveFailurePolicy::FailFast if failed > 0 => Some("failed_fast"),
        v1::WaveFailurePolicy::FailFast if done >= threshold => Some("satisfied"),
        v1::WaveFailurePolicy::FailFast => all_terminal.then_some("unsatisfied"),
        _ if !all_terminal => None,
        v1::WaveFailurePolicy::RequireExcuse if unexcused > 0 => Some("excuse_required"),
        _ if done >= threshold => Some("satisfied"),
        _ => Some("unsatisfied"),
    }
}

/// Members with their thread and last turn as the result pointer; an explicit stop counts as an excuse.
fn wave_members(tx: &Tx, wave_id: &str) -> Vec<MemberResult> {
    tx.rows::<v1::Agent>()
        .iter()
        .filter(|(_, agent)| agent.wave_id.as_deref() == Some(wave_id))
        .map(|(id, agent)| {
            let meta = tx.internal_ref().agents.get(id);
            MemberResult {
                agent_id: id.clone(),
                state: agent_state(agent),
                excused: agent_state(agent) == Some(AgentState::Stopped)
                    && meta.is_some_and(|m| m.explicit_stop),
                thread_id: agent.thread_id.clone(),
                turn_id: meta.map(|m| m.turn_id.clone()).unwrap_or_default(),
            }
        })
        .collect()
}

fn write_child_results(
    tx: &mut Tx,
    wave: &v1::Wave,
    outcome: &str,
    members: &[MemberResult],
) -> v1::Ref {
    let wave_id = ref_id(&wave.r#ref);
    let body = serde_json::json!({
        "wave_id": wave_id,
        "generation": wave.generation,
        "outcome": outcome,
        "members": members.iter().map(|m| serde_json::json!({
            "agent_id": m.agent_id,
            "state": m.state.map(|s| s.as_str_name()),
            "result_ref": { "thread_id": m.thread_id, "turn_id": m.turn_id },
        })).collect::<Vec<_>>(),
    });
    let bytes = body.to_string().into_bytes();
    let artifact_id = format!("wave-results-{wave_id}-{}", wave.generation);
    let artifact_ref = tx.make_ref("artifacts", &artifact_id, 1);
    tx.put(v1::Artifact {
        r#ref: Some(artifact_ref.clone()),
        source_revision: format!("wave:{wave_id}:{}", wave.generation),
        digest: sha256_prefixed(&bytes),
        media_type: "application/json".to_owned(),
        size_bytes: bytes.len() as u64,
        author_id: wave.parent_id.clone(),
    });
    for (ordinal, slice) in bytes.chunks(RESULTS_CHUNK_BYTES).enumerate() {
        tx.put(v1::Chunk {
            r#ref: Some(tx.make_ref("chunks", &format!("{artifact_id}/{ordinal}"), 1)),
            ordinal: ordinal as u64,
            data: slice.to_vec(),
            digest: sha256_prefixed(slice),
        });
    }
    artifact_ref
}

fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes)))
}

/// A Stopped, Done, Failed or stopping agent, or one in a paused mission, holds its inbox until resume.
pub(crate) fn wake_deliverable(tx: &Tx, agent_id: &str) -> bool {
    let Some(agent) = tx.get::<v1::Agent>(agent_id) else {
        return false;
    };
    let stopping = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .is_some_and(|meta| meta.explicit_stop);
    if stopping || is_terminal(agent_state(agent)) {
        return false;
    }
    let mission_id = super::mission_of_agent(tx.state(), agent_id).unwrap_or_default();
    tx.get::<v1::Mission>(&mission_id)
        .is_none_or(|mission| pause_phase(mission) == v1::PausePhase::Live)
}

fn sql_err(_: rusqlite::Error) -> Rejection {
    issue(IssueCode::Unsupported)
}

/// How a Send that may carry the agent's inbox snapshot ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendRetired {
    /// Its turn started, so the runtime has the snapshot: exactly the snapshot drains.
    Started,
    /// The runtime may or may not have it: the snapshot is resent under its key after backoff.
    Uncertain,
    /// Proven never executed (directly, by reconciliation or permanently): resent after backoff.
    NotDelivered,
    /// Retired before dispatch (fence moved, cancelled, nothing to carry): no backoff, waits for a trigger.
    Superseded,
}

/// What may (re-)pend the agent's one carrier row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// A push, a settled turn or the maintenance tick at this time: honours backoff and an unsettled turn.
    Due(i64),
    /// Owner resume or restart: the owner has taken the turn, so neither gate applies.
    Resume,
}

const RETRY_BASE_MS: i64 = 30_000;
const RETRY_CAP_MS: i64 = 10 * 60 * 1000;

/// The intent key of the agent's only system carrier row; retries update it in place.
pub fn carrier_key(agent_id: &str) -> String {
    format!("system_carrier:{agent_id}")
}

fn backoff_ms(failures: u32) -> i64 {
    (RETRY_BASE_MS << failures.saturating_sub(1).min(16)).min(RETRY_CAP_MS)
}

/// Hash of the frozen entries: stable across every resend of one snapshot, so a runtime can dedupe.
fn snapshot_hash(agent_id: &str, entries: &[SystemWake]) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(agent_id.as_bytes());
    for wake in entries {
        hasher.update([0]);
        hasher.update(wake.transcript_id.as_bytes());
    }
    hex::encode(hasher.finalize())[..16].to_owned()
}

fn delivery_key(agent_id: &str, entries: &[SystemWake]) -> String {
    format!(
        "system_inbox:{agent_id}:{}",
        snapshot_hash(agent_id, entries)
    )
}

/// The frozen entries: the inbox prefix the snapshot holds, or the whole inbox when none is frozen.
fn snapshot_len(meta: &AgentMeta) -> usize {
    meta.inbox_claim
        .as_ref()
        .map_or(meta.system_inbox.len(), |claim| claim.count)
        .min(meta.system_inbox.len())
}

/// Pushes a system wake into the agent's durable inbox; it is appended to the input of the agent's next turn.
/// `key` makes the push idempotent; `attachment` is linked from the transcript notice.
pub fn enqueue_system_wake(
    tx: &mut Tx,
    agent_id: &str,
    key: &str,
    text: String,
    attachment: Option<v1::Ref>,
) -> Result<(), Rejection> {
    let agent = tx
        .get::<v1::Agent>(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    if inbox_holds(tx, agent_id, key) {
        return Ok(());
    }
    let ordinal = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0)
        + 1;
    let id = tx.next_id("transcript");
    tx.put(v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &id, 1)),
        thread_id: agent.thread_id.clone(),
        turn_id: String::new(),
        ordinal,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
            author_id: "system".to_owned(),
            text: text.clone(),
            continuation_ref: attachment,
            author_role: Some(v1::TranscriptSpeakerRole::TranscriptSpeakerSystem as i32),
            author_label: Some("System".to_owned()),
        })),
        ..Default::default()
    });
    tx.internal()
        .agents
        .entry(agent_id.to_owned())
        .or_default()
        .system_inbox
        .push(SystemWake {
            key: key.to_owned(),
            text,
            transcript_id: id,
        });
    let now_ms = tx.now.timestamp_millis();
    schedule_carrier(tx, agent_id, Trigger::Due(now_ms))
}

/// Whether `key` is still waiting in the agent's inbox.
pub(crate) fn inbox_holds(tx: &Tx, agent_id: &str, key: &str) -> bool {
    tx.internal_ref()
        .agents
        .get(agent_id)
        .is_some_and(|meta| meta.system_inbox.iter().any(|wake| wake.key == key))
}

/// Drops a queued wake that no longer applies; a snapshot it empties dissolves with its backoff.
pub(crate) fn withdraw_system_wake(tx: &mut Tx, agent_id: &str, key: &str) {
    let Some(meta) = tx.internal().agents.get_mut(agent_id) else {
        return;
    };
    let Some(index) = meta.system_inbox.iter().position(|wake| wake.key == key) else {
        return;
    };
    meta.system_inbox.remove(index);
    let Some(claim) = meta.inbox_claim.as_mut() else {
        return;
    };
    if index < claim.count {
        claim.count -= 1;
    }
    if claim.count == 0 {
        meta.inbox_claim = None;
        meta.inbox_failures = 0;
        meta.inbox_retry_at_ms = None;
    }
}

/// Turn-boundary hook: a settled turn lets the next carrier go.
pub fn on_turn_settled(tx: &mut Tx, agent_id: &str) -> Result<(), Rejection> {
    let now_ms = tx.now.timestamp_millis();
    schedule_carrier(tx, agent_id, Trigger::Due(now_ms))
}

/// The only (re-)pend of the agent's single carrier row; never called on retirement, so no pass re-dispatches what it retired.
fn schedule_carrier(tx: &mut Tx, agent_id: &str, trigger: Trigger) -> Result<(), Rejection> {
    let Some(meta) = tx.internal_ref().agents.get(agent_id).cloned() else {
        return Ok(());
    };
    if meta.system_inbox.is_empty() || !wake_deliverable(tx, agent_id) {
        return Ok(());
    }
    if let Trigger::Due(now_ms) = trigger
        && (!meta.turn_settled || meta.inbox_retry_at_ms.is_some_and(|at| at > now_ms))
    {
        return Ok(());
    }
    if super::unsettled_send(tx, agent_id)? {
        return Ok(());
    }
    let key = carrier_key(agent_id);
    let count = snapshot_len(&meta);
    let entries = &meta.system_inbox[..count];
    let hash = snapshot_hash(agent_id, entries);
    let command_id = delivery_key(agent_id, entries);
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.inbox_claim = Some(InboxClaim {
            intent_key: key.clone(),
            count,
        });
    }
    let agent = tx
        .get::<v1::Agent>(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let turn_generation = meta.turn_generation + 1;
    let payload = AgentOutboxPayload::Send {
        agent_id: agent_id.to_owned(),
        thread_id: agent.thread_id,
        turn_id: format!("turn-{agent_id}-inbox-{hash}"),
        turn_generation,
        payload_text: String::new(),
        command_id,
        actor: String::new(),
        device_id: String::new(),
        target_bytes: Vec::new(),
        result_ref_bytes: Vec::new(),
        revision: turn_generation,
    };
    let bytes = encode_intent(tx, agent_id, &payload)?;
    tx.sql
        .execute(
            "INSERT INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor)
             VALUES (?1, ?2, 'agents', ?3, ?4, 'pending', (SELECT COALESCE(MAX(created_cursor), 0) + 1 FROM outbox))
             ON CONFLICT (intent_key) DO UPDATE SET
               state = 'pending', payload = excluded.payload, created_cursor = excluded.created_cursor",
            params![key, OUTBOX_KIND_SEND, agent_id, bytes],
        )
        .map_err(sql_err)?;
    Ok(())
}

/// Maintenance: re-pends carriers whose backoff has elapsed, and any inbox a settled turn left waiting.
pub async fn retry_parked_inboxes(
    daemon: &crate::daemon::AkortDaemon,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), tonic::Status> {
    let now_ms = now.timestamp_millis();
    let due: Vec<String> = daemon.read(|s| {
        s.internal
            .agents
            .iter()
            .filter(|(_, meta)| {
                !meta.system_inbox.is_empty()
                    && meta.turn_settled
                    && meta.inbox_retry_at_ms.is_none_or(|at| at <= now_ms)
            })
            .map(|(id, _)| id.clone())
            .collect()
    });
    if due.is_empty() {
        return Ok(());
    }
    daemon
        .host(move |tx| {
            for agent_id in &due {
                schedule_carrier(tx, agent_id, Trigger::Due(now_ms))?;
            }
            Ok(())
        })
        .await?
        .map_err(crate::error::issue_status)
}

const ENVELOPE_INBOX_BASE: &str = "inbox_base";

/// Claim-tx hook for a Send: carries the frozen snapshot (adopting it unless in flight elsewhere); false if nothing to say.
pub(super) fn attach_inbox(
    tx: &mut Tx,
    intent: &mut super::ClaimedAgentIntent,
) -> Result<bool, Rejection> {
    let super::AgentDispatchAction::Send { payload_text } = &mut intent.dispatch.action else {
        return Ok(true);
    };
    let agent_id = intent.dispatch.agent_id.clone();
    let intent_key = intent.dispatch.intent_key.clone();
    let row: Vec<u8> = tx
        .sql
        .query_row(
            "SELECT payload FROM outbox WHERE intent_key = ?1",
            [&intent_key],
            |row| row.get(0),
        )
        .map_err(sql_err)?;
    let mut value: serde_json::Value =
        serde_json::from_slice(&row).map_err(|_| issue(IssueCode::Unsupported))?;
    let base = value
        .get(ENVELOPE_INBOX_BASE)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| payload_text.clone());
    let meta = tx
        .internal_ref()
        .agents
        .get(&agent_id)
        .cloned()
        .unwrap_or_default();
    let held_elsewhere = match &meta.inbox_claim {
        Some(claim) if claim.intent_key != intent_key => in_flight(tx, &claim.intent_key)?,
        _ => false,
    };
    let count = if held_elsewhere {
        0
    } else {
        snapshot_len(&meta)
    };
    let entries = &meta.system_inbox[..count];
    let key = (!entries.is_empty()).then(|| delivery_key(&agent_id, entries));
    let header = key.as_ref().map(|key| format!("[{key}]"));
    let full = std::iter::once(base.as_str())
        .chain(header.as_deref())
        .chain(entries.iter().map(|wake| wake.text.as_str()))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if full.is_empty() {
        return Ok(false);
    }
    if let Some(key) = key {
        if let Some(meta) = tx.internal().agents.get_mut(&agent_id) {
            meta.inbox_claim = Some(InboxClaim {
                intent_key: intent_key.clone(),
                count,
            });
        }
        let object = value
            .as_object_mut()
            .ok_or_else(|| issue(IssueCode::Unsupported))?;
        object.insert(ENVELOPE_INBOX_BASE.to_owned(), base.into());
        object.insert("payload_text".to_owned(), full.clone().into());
        if intent_key == carrier_key(&agent_id) {
            object.insert("command_id".to_owned(), key.clone().into());
            intent.dispatch.command_id = key;
        }
        let bytes = serde_json::to_vec(&value).map_err(|_| issue(IssueCode::Unsupported))?;
        tx.sql
            .execute(
                "UPDATE outbox SET payload = ?2 WHERE intent_key = ?1",
                params![intent_key, bytes],
            )
            .map_err(sql_err)?;
    }
    *payload_text = full;
    Ok(true)
}

fn in_flight(tx: &Tx, intent_key: &str) -> Result<bool, Rejection> {
    tx.sql
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox WHERE intent_key = ?1 AND state = 'claimed')",
            [intent_key],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
        .map_err(sql_err)
}

fn send_target(tx: &Tx, intent_key: &str) -> Result<Option<String>, Rejection> {
    tx.sql
        .query_row(
            "SELECT target_id FROM outbox WHERE intent_key = ?1 AND kind = ?2 AND target_kind = 'agents'",
            params![intent_key, OUTBOX_KIND_SEND],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_err)
}

/// Settles a retired Send against its snapshot: Started drains exactly it, failures back off, nothing is pended here.
pub(crate) fn on_send_retired(
    tx: &mut Tx,
    intent_key: &str,
    outcome: SendRetired,
) -> Result<(), Rejection> {
    let Some(agent_id) = send_target(tx, intent_key)? else {
        return Ok(());
    };
    let now_ms = tx.now.timestamp_millis();
    let drained = {
        let Some(meta) = tx.internal().agents.get_mut(&agent_id) else {
            return Ok(());
        };
        if meta
            .inbox_claim
            .as_ref()
            .is_none_or(|claim| claim.intent_key != intent_key)
        {
            return Ok(());
        }
        match outcome {
            SendRetired::Started => {
                let count = snapshot_len(meta);
                meta.inbox_claim = None;
                meta.inbox_failures = 0;
                meta.inbox_retry_at_ms = None;
                let ids: Vec<String> = meta
                    .system_inbox
                    .drain(..count)
                    .map(|wake| wake.transcript_id)
                    .collect();
                Some((meta.turn_id.clone(), ids))
            }
            SendRetired::Uncertain | SendRetired::NotDelivered => {
                meta.inbox_failures = meta.inbox_failures.saturating_add(1);
                meta.inbox_retry_at_ms = Some(now_ms + backoff_ms(meta.inbox_failures));
                None
            }
            SendRetired::Superseded => None,
        }
    };
    let Some((turn_id, ids)) = drained else {
        return Ok(());
    };
    for id in ids {
        if let Some(mut item) = tx.get::<v1::TranscriptItem>(&id).cloned() {
            item.turn_id = turn_id.clone();
            bump(&mut item.r#ref);
            tx.put(item);
        }
    }
    Ok(())
}
