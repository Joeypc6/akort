//! Wave membership, sealing and the once-per-generation barrier that wakes the parent.

use akort_proto::v1;
use akort_proto::v1::{AgentState, IssueCode};
use prost::Message;
use rusqlite::{OptionalExtension, params};
use sha2::Digest;

use super::{AgentOutboxPayload, OUTBOX_KIND_SEND, bump, encode_intent, pause_phase};
use crate::clock::ts;
use crate::error::{Rejection, invalid, issue, not_found, revision_conflict};
use crate::state::{WakeRecord, WaveMeta, agent_state, ref_id};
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

/// Resume/restart hook: re-evaluates the parent's sealed waves, then delivers every undelivered wake in one continuation.
pub fn on_parent_resumed(tx: &mut Tx, agent_id: &str) -> Result<(), Rejection> {
    if !is_parent(tx, agent_id) || !wake_deliverable(tx, agent_id) {
        return Ok(());
    }
    let waves = parent_waves(tx, agent_id);
    for wave_id in &waves {
        evaluate_barrier(tx, wave_id)?;
    }
    deliver_undelivered(tx, agent_id, &waves)
}

/// Send-settlement hook, after its turn started: clears the wakes that turn carried and re-fences queued system wakes.
pub fn on_send_started(tx: &mut Tx, agent_id: &str, intent_key: &str) -> Result<(), Rejection> {
    if is_parent(tx, agent_id) {
        for wave_id in parent_waves(tx, agent_id) {
            if let Some(meta) = tx.internal().wave_meta.get_mut(&wave_id)
                && meta
                    .wake_pending
                    .as_ref()
                    .is_some_and(|record| record.receipt_ref == intent_key)
            {
                meta.wake_pending = None;
            }
        }
    }
    for (key, payload) in pending_system_sends(tx, agent_id)? {
        let bytes = restamp(tx, agent_id, &payload, None)?;
        update_pending_payload(tx, &key, &bytes)?;
    }
    Ok(())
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
    {
        let meta = tx
            .internal()
            .wave_meta
            .entry(wave_id.to_owned())
            .or_default();
        meta.retired = true;
        meta.wake_pending = Some(WakeRecord {
            generation: wave.generation,
            receipt_ref: String::new(),
            child_results_ref: results_ref.id.clone(),
        });
    }
    if wake_deliverable(tx, &parent) {
        deliver_undelivered(tx, &parent, &[wave_id.to_owned()])?;
    }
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

/// A Stopped, Done or Failed parent, or one in a paused mission, parks the wake until resume.
pub(crate) fn wake_deliverable(tx: &Tx, agent_id: &str) -> bool {
    let Some(agent) = tx.get::<v1::Agent>(agent_id) else {
        return false;
    };
    if is_terminal(agent_state(agent)) {
        return false;
    }
    let mission_id = super::mission_of_agent(tx.state(), agent_id).unwrap_or_default();
    tx.get::<v1::Mission>(&mission_id)
        .is_none_or(|mission| pause_phase(mission) == v1::PausePhase::Live)
}

/// Enqueues one continuation for every fired wake whose carrier is not live; each record keeps its carrier key.
fn deliver_undelivered(tx: &mut Tx, parent: &str, waves: &[String]) -> Result<(), Rejection> {
    let mut lines = Vec::new();
    let mut carried = Vec::new();
    let mut attachment = None;
    for wave_id in waves {
        let Some(record) = tx
            .internal_ref()
            .wave_meta
            .get(wave_id)
            .and_then(|meta| meta.wake_pending.clone())
        else {
            continue;
        };
        if !record.receipt_ref.is_empty() && outbox_live(tx, &record.receipt_ref)? {
            continue;
        }
        lines.push(format!(
            "Wave {wave_id} finished (generation {}). Child results: artifact {}.",
            record.generation, record.child_results_ref
        ));
        attachment.get_or_insert_with(|| tx.make_ref("artifacts", &record.child_results_ref, 1));
        carried.push(wave_id.clone());
    }
    let Some(first) = carried.first() else {
        return Ok(());
    };
    let key = enqueue_system_wake(
        tx,
        parent,
        &format!("wave_wake:{first}"),
        lines.join("\n"),
        attachment,
    )?;
    for wave_id in carried {
        if let Some(record) = tx
            .internal()
            .wave_meta
            .get_mut(&wave_id)
            .and_then(|meta| meta.wake_pending.as_mut())
        {
            record.receipt_ref = key.clone();
        }
    }
    Ok(())
}

fn sql_err(_: rusqlite::Error) -> Rejection {
    issue(IssueCode::Unsupported)
}

/// True while the outbox row for `intent_key` is pending or claimed.
pub(crate) fn outbox_live(tx: &Tx, intent_key: &str) -> Result<bool, Rejection> {
    let state: Option<String> = tx
        .sql
        .query_row(
            "SELECT state FROM outbox WHERE intent_key = ?1",
            [intent_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_err)?;
    Ok(state.is_some_and(|s| s != "done"))
}

/// Pending system-authored Sends (empty actor) for `agent_id`, oldest first.
fn pending_system_sends(tx: &Tx, agent_id: &str) -> Result<Vec<(String, Vec<u8>)>, Rejection> {
    let mut stmt = tx
        .sql
        .prepare(
            "SELECT intent_key, payload FROM outbox
             WHERE kind = ?1 AND target_kind = 'agents' AND target_id = ?2 AND state = 'pending'
             ORDER BY created_cursor ASC, intent_key ASC",
        )
        .map_err(sql_err)?;
    let rows = stmt
        .query_map(params![OUTBOX_KIND_SEND, agent_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map_err(sql_err)?;
    Ok(rows
        .into_iter()
        .filter(|(_, payload)| {
            matches!(
                serde_json::from_slice::<AgentOutboxPayload>(payload),
                Ok(AgentOutboxPayload::Send { ref actor, .. }) if actor.is_empty()
            )
        })
        .collect())
}

/// Re-encodes a pending Send for the agent's live turn fence, appending `extra` to its text.
fn restamp(
    tx: &Tx,
    agent_id: &str,
    payload: &[u8],
    extra: Option<&str>,
) -> Result<Vec<u8>, Rejection> {
    let mut send: AgentOutboxPayload =
        serde_json::from_slice(payload).map_err(|_| issue(IssueCode::Unsupported))?;
    if let AgentOutboxPayload::Send {
        payload_text,
        turn_generation,
        revision,
        ..
    } = &mut send
    {
        if let Some(extra) = extra {
            payload_text.push_str("\n\n");
            payload_text.push_str(extra);
        }
        let next = tx
            .internal_ref()
            .agents
            .get(agent_id)
            .map_or(1, |meta| meta.turn_generation + 1);
        *turn_generation = next;
        *revision = next;
    }
    encode_intent(tx, agent_id, &send)
}

fn update_pending_payload(tx: &Tx, intent_key: &str, payload: &[u8]) -> Result<(), Rejection> {
    tx.sql
        .execute(
            "UPDATE outbox SET payload = ?2 WHERE intent_key = ?1 AND state = 'pending'",
            params![intent_key, payload],
        )
        .map_err(sql_err)?;
    Ok(())
}

/// Queues a system-authored turn on `agent_id` and returns the carrying intent key.
/// At most one system Send per agent is pending: a later wake merges into it under the live fence,
/// so two wakes never race one turn fence.
pub(crate) fn enqueue_system_wake(
    tx: &mut Tx,
    agent_id: &str,
    intent_key: &str,
    text: String,
    attachment: Option<v1::Ref>,
) -> Result<String, Rejection> {
    let agent = tx
        .get::<v1::Agent>(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let ordinal = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0)
        + 1;
    let turn_id = format!("turn-{agent_id}-{ordinal}");
    let id = tx.next_id("transcript");
    let item = v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &id, 1)),
        thread_id: agent.thread_id.clone(),
        turn_id: turn_id.clone(),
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
    };
    let result = item.r#ref.clone();
    tx.put(item);
    if let Some((key, payload)) = pending_system_sends(tx, agent_id)?.into_iter().next() {
        let bytes = restamp(tx, agent_id, &payload, Some(&text))?;
        update_pending_payload(tx, &key, &bytes)?;
        return Ok(key);
    }
    let taken: bool = tx
        .sql
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox WHERE intent_key = ?1)",
            [intent_key],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
        .map_err(sql_err)?;
    let key = if taken {
        format!("{intent_key}:{}", tx.next_id("wake"))
    } else {
        intent_key.to_owned()
    };
    let turn_generation = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .map_or(1, |meta| meta.turn_generation + 1);
    let payload = AgentOutboxPayload::Send {
        agent_id: agent_id.to_owned(),
        thread_id: agent.thread_id,
        turn_id,
        turn_generation,
        payload_text: text,
        command_id: key.clone(),
        actor: String::new(),
        device_id: String::new(),
        target_bytes: Vec::new(),
        result_ref_bytes: result
            .as_ref()
            .map(Message::encode_to_vec)
            .unwrap_or_default(),
        revision: turn_generation,
    };
    let bytes = encode_intent(tx, agent_id, &payload)?;
    // Written now so a later wake in this same tx finds and merges into it; the staged copy only wakes the worker.
    tx.sql
        .execute(
            "INSERT INTO outbox (intent_key, kind, target_kind, target_id, payload, state, created_cursor)
             VALUES (?1, ?2, 'agents', ?3, ?4, 'pending', ?5)",
            params![key, OUTBOX_KIND_SEND, agent_id, bytes, tx.next_cursor as i64],
        )
        .map_err(sql_err)?;
    tx.enqueue(key.clone(), OUTBOX_KIND_SEND, ("agents", agent_id), bytes);
    Ok(key)
}
