//! Mission, tree and queue decisions plus ⌘K search. Pure functions of the projection and the command.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use akort_proto::v1;
use akort_proto::v1::{AgentState, IssueCode};
use prost::Message;
use rusqlite::params;
use tokio::sync::watch;
use tonic::Status;

use crate::Io;
use crate::clock::ts;
use crate::daemon::AkortDaemon;
use crate::error::{conflict_with, invalid, issue, issue_status, not_found, revision_conflict};
use crate::scheduler;
use crate::state::{AgentMeta, DaemonState, MissionMeta, agent_state, ref_id};
use crate::storage::{Accepted, Decision, Tx};

pub const OUTBOX_KIND_STEER: &str = "steer_agent";
pub const OUTBOX_KIND_RESTART_AGENT: &str = "restart_agent";

fn format_agent_intent_key(
    prefix: &str,
    agent_id: &str,
    actor: &str,
    device_id: &str,
    command_id: &str,
) -> String {
    format!(
        "{prefix}:{}:{}:{}:{}:{}:{}:{}:{}",
        agent_id.len(),
        agent_id,
        actor.len(),
        actor,
        device_id.len(),
        device_id,
        command_id.len(),
        command_id,
    )
}

pub fn steer_intent_key(agent_id: &str, actor: &str, device_id: &str, command_id: &str) -> String {
    format_agent_intent_key("steer", agent_id, actor, device_id, command_id)
}

pub fn restart_intent_key(
    agent_id: &str,
    actor: &str,
    device_id: &str,
    command_id: &str,
) -> String {
    format_agent_intent_key("restart", agent_id, actor, device_id, command_id)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentOutboxPayload {
    Steer {
        agent_id: String,
        thread_id: String,
        turn_id: String,
        turn_generation: u64,
        method: i32,
        payload_text: String,
        promoted_item_id: Option<String>,
        command_id: String,
        actor: String,
        #[serde(default)]
        device_id: String,
        target_bytes: Vec<u8>,
        result_ref_bytes: Vec<u8>,
        revision: u64,
    },
    RestartAgent {
        agent_id: String,
        thread_id: String,
        turn_id: String,
        turn_generation: u64,
        context_policy: i32,
        command_id: String,
        actor: String,
        #[serde(default)]
        device_id: String,
        target_bytes: Vec<u8>,
        result_ref_bytes: Vec<u8>,
        revision: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentDispatchAction {
    Steer {
        method: v1::SteerMethod,
        payload_text: String,
        promoted_item_id: Option<String>,
    },
    RestartAgent {
        context_policy: v1::ContextPolicy,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDispatch {
    pub intent_key: String,
    pub claim_generation: u64,
    pub agent_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub turn_generation: u64,
    pub command_id: String,
    pub action: AgentDispatchAction,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DispatchError {
    #[error("transient dispatch failure: {0}")]
    Transient(String),
    #[error("permanent dispatch failure: {0}")]
    Permanent(String),
}

/// Runtime acknowledgment proving a provider runtime accepted and owns an outbox dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchAck {
    pub runtime_ack_id: String,
}

impl DispatchAck {
    pub fn new(runtime_ack_id: impl Into<String>) -> Self {
        Self {
            runtime_ack_id: runtime_ack_id.into(),
        }
    }
}

/// Result of querying a runtime by stable `intent_key` before retrying an interrupted claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileOutcome {
    /// The runtime already accepted and executed this exact `intent_key`.
    Confirmed(DispatchAck),
    /// Proof of non-execution: safe to re-claim and dispatch.
    NotExecuted,
    /// Outcome is unknowable; fence further execution instead of blind retry.
    Uncertain(String),
}

pub trait AgentRunner: Send + Sync {
    fn dispatch(&self, intent: AgentDispatch) -> Io<'_, Result<DispatchAck, DispatchError>>;

    /// Queries the runtime by stable `intent_key` before re-dispatching an interrupted claim.
    fn reconcile(&self, _intent_key: &str) -> Io<'_, Result<ReconcileOutcome, DispatchError>> {
        Box::pin(async {
            Ok(ReconcileOutcome::Uncertain(
                "reconciliation unsupported".into(),
            ))
        })
    }
}

const OUTBOX_RETRY_INITIAL: Duration = Duration::from_millis(50);
const OUTBOX_RETRY_MAX: Duration = Duration::from_secs(5);

struct OutboxWorkerGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for OutboxWorkerGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

fn worker_stopped(
    daemon_shutdown: &watch::Receiver<bool>,
    local_stop: &Option<watch::Receiver<bool>>,
) -> bool {
    *daemon_shutdown.borrow() || local_stop.as_ref().is_some_and(|rx| *rx.borrow())
}

async fn wait_worker_stop(
    daemon_shutdown: &mut watch::Receiver<bool>,
    local_stop: &mut Option<watch::Receiver<bool>>,
) {
    match local_stop {
        Some(local) => {
            tokio::select! {
                _ = daemon_shutdown.wait_for(|stopped| *stopped) => {}
                _ = local.wait_for(|stopped| *stopped) => {}
            }
        }
        None => {
            let _ = daemon_shutdown.wait_for(|stopped| *stopped).await;
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AgentOutboxReport {
    pub claimed: usize,
    pub settled: usize,
    pub retryable: usize,
    pub failed: usize,
    pub uncertain: usize,
}

struct ClaimedAgentIntent {
    dispatch: AgentDispatch,
    actor: String,
    device_id: String,
    target: Option<v1::Target>,
    result_ref: Option<v1::Ref>,
    revision: u64,
}

pub(crate) fn meta(
    meta: &Option<v1::CommandMeta>,
) -> Result<&v1::CommandMeta, crate::error::Rejection> {
    meta.as_ref().ok_or_else(invalid)
}

pub(crate) fn target(
    meta_field: &Option<v1::CommandMeta>,
) -> Result<&v1::Target, crate::error::Rejection> {
    meta(meta_field)?.target.as_ref().ok_or_else(invalid)
}

pub(crate) fn required(value: Option<&String>) -> Result<String, crate::error::Rejection> {
    value.filter(|v| !v.is_empty()).cloned().ok_or_else(invalid)
}

pub(crate) fn expect_revision(
    meta_field: &Option<v1::CommandMeta>,
    current: u64,
) -> Result<(), crate::error::Rejection> {
    if meta(meta_field)?.expected_revision == current {
        Ok(())
    } else {
        Err(revision_conflict(current))
    }
}

pub(crate) fn enum_field<E: TryFrom<i32>>(
    field: &'static str,
    raw: Option<i32>,
) -> Result<E, crate::error::Rejection> {
    akort_proto::require_enum(field, raw).map_err(|_| invalid())
}

pub(crate) fn revision(value: &Option<v1::Ref>) -> u64 {
    value.as_ref().map(|r| r.revision).unwrap_or_default()
}

/// Increments the revision on a row's `Ref`, returning the new revision.
pub(crate) fn bump(value: &mut Option<v1::Ref>) -> u64 {
    let r = value.get_or_insert_with(Default::default);
    r.revision += 1;
    r.revision
}

pub(crate) fn agent_target(
    meta_field: &Option<v1::CommandMeta>,
) -> Result<String, crate::error::Rejection> {
    required(target(meta_field)?.entity_id.as_ref())
}

pub(crate) fn mission_of_agent(state: &DaemonState, agent_id: &str) -> Option<String> {
    state
        .internal
        .agents
        .get(agent_id)
        .map(|meta| meta.mission_id.clone())
}

pub(crate) fn pause_phase(mission: &v1::Mission) -> v1::PausePhase {
    mission
        .pause_phase
        .and_then(|raw| v1::PausePhase::try_from(raw).ok())
        .unwrap_or(v1::PausePhase::Live)
}

/// Recomputes derived mission counts after agent or request transitions; writes only on change.
pub(crate) fn refresh_mission(tx: &mut Tx, mission_id: &str) {
    let Some(mut mission) = tx.get::<v1::Mission>(mission_id).cloned() else {
        return;
    };
    let counts = tx.state().agent_counts(mission_id);
    let request_count = tx
        .rows::<v1::OwnerRequest>()
        .values()
        .filter(|request| {
            request.resolution.is_none()
                && mission_of_agent(tx.state(), &request.source_id).as_deref() == Some(mission_id)
        })
        .count() as u64;
    if mission.counts.as_ref() != Some(&counts) || mission.request_count != request_count {
        mission.counts = Some(counts);
        mission.request_count = request_count;
        bump(&mut mission.r#ref);
        tx.put(mission);
    }
}

pub(crate) fn set_agent_state(tx: &mut Tx, agent_id: &str, state: AgentState) -> Option<u64> {
    let mut agent = tx.get::<v1::Agent>(agent_id).cloned()?;
    if agent_state(&agent) == Some(state) && agent.overlay.is_none() {
        return Some(revision(&agent.r#ref));
    }
    agent.state = Some(state as i32);
    if !matches!(
        state,
        AgentState::Running | AgentState::Waiting | AgentState::Queued
    ) {
        agent.overlay = None;
    }
    let rev = bump(&mut agent.r#ref);
    tx.put(agent);
    Some(rev)
}

pub(crate) fn create_project(tx: &mut Tx, request: &v1::CreateProjectRequest) -> Decision {
    let workspace = request.workspace_ref.clone().ok_or_else(invalid)?;
    if workspace.id.is_empty() {
        return Err(invalid());
    }
    let id = tx.next_id("project");
    let project = v1::Project {
        r#ref: Some(tx.make_ref("projects", &id, 1)),
        name: workspace.id.clone(),
        workspace_ref: Some(workspace),
        created_at: Some(ts(tx.now)),
    };
    let result = project.r#ref.clone();
    tx.put(project);
    Ok(Accepted::completed(1, result))
}

pub(crate) fn create_mission(tx: &mut Tx, request: &v1::CreateMissionRequest) -> Decision {
    let target = target(&request.meta)?;
    let project_id = required(target.project_id.as_ref())?;
    let goal = request.goal.trim();
    let title = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if goal.is_empty() && title.is_none() {
        return Err(invalid());
    }
    let _: v1::RuntimeMode = enum_field("runtime_mode", request.runtime_mode)?;
    let _: v1::InteractionMode = enum_field("interaction_mode", request.interaction_mode)?;
    let _: v1::WorktreePolicy = enum_field("worktree_policy", request.worktree_policy)?;
    if tx.get::<v1::Project>(&project_id).is_none() {
        return Err(not_found());
    }
    let stages = request
        .stages_ref
        .clone()
        .filter(|r| !r.id.is_empty())
        .unwrap_or_else(|| tx.make_ref("stages", "guided", 1));
    let title = title.unwrap_or_else(|| goal.chars().take(80).collect());
    let mission_id = tx.next_id("mission");
    let root_id = tx.next_id("agent");
    let root_thread_id = format!("thread-{root_id}");
    let root_turn_id = format!("turn-{root_id}-1");
    let initial_state = if goal.is_empty() {
        AgentState::Waiting
    } else {
        AgentState::Running
    };
    let root = v1::Agent {
        r#ref: Some(tx.make_ref("agents", &root_id, 1)),
        parent_id: None,
        thread_id: root_thread_id.clone(),
        title: "Coordinator".to_owned(),
        role_key: "coordinator".to_owned(),
        state: Some(initial_state as i32),
        stage_ref: Some(stages.clone()),
        execution_environment_id: tx.env.to_owned(),
        ..Default::default()
    };
    let env = tx.env.to_owned();
    tx.internal().agents.insert(
        root_id.clone(),
        AgentMeta {
            mission_id: mission_id.clone(),
            turn_id: root_turn_id.clone(),
            turn_settled: true,
            ..Default::default()
        },
    );
    tx.put(root);
    if !goal.is_empty() {
        let item_id = tx.next_id("transcript");
        tx.put(v1::TranscriptItem {
            r#ref: Some(tx.make_ref("transcript", &item_id, 1)),
            thread_id: root_thread_id,
            turn_id: root_turn_id,
            wave_id: String::new(),
            ordinal: 1,
            occurred_at: Some(ts(tx.now)),
            body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
                author_id: tx.actor.to_owned(),
                text: goal.to_owned(),
                continuation_ref: None,
                author_role: Some(v1::TranscriptSpeakerRole::TranscriptSpeakerOwner as i32),
                author_label: Some("Owner".to_owned()),
            })),
        });
    }
    if let Some(route) = &request.initial_route {
        scheduler::pin_initial_route(tx, &root_id, route)?;
    }
    tx.internal().missions.insert(
        mission_id.clone(),
        MissionMeta {
            owner_epoch: 1,
            owner_environment_id: env,
            checkpoint: None,
        },
    );
    let counts = tx.state().agent_counts(&mission_id);
    let mission = v1::Mission {
        r#ref: Some(tx.make_ref("missions", &mission_id, 1)),
        project_id,
        root_id,
        title,
        stage_ref: Some(stages),
        pause_phase: Some(v1::PausePhase::Live as i32),
        counts: Some(counts),
        request_count: 0,
        ..Default::default()
    };
    let result = mission.r#ref.clone();
    tx.put(mission);
    Ok(Accepted::completed(1, result))
}

pub(crate) fn archive_mission(tx: &mut Tx, request: &v1::ArchiveMissionRequest) -> Decision {
    let mission_id = required(target(&request.meta)?.mission_id.as_ref())?;
    let mut mission = tx
        .get::<v1::Mission>(&mission_id)
        .cloned()
        .ok_or_else(not_found)?;
    expect_revision(&request.meta, revision(&mission.r#ref))?;
    mission.archived = request.archived;
    let rev = bump(&mut mission.r#ref);
    let result = mission.r#ref.clone();
    tx.put(mission);
    Ok(Accepted::completed(rev, result))
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|v| !v.is_empty())
}

/// The one agent a thread-addressed command targets and its canonical stored target; contradictions are rejected.
fn thread_agent(
    tx: &Tx,
    target: &v1::Target,
) -> Result<(v1::Agent, v1::Target), crate::error::Rejection> {
    let thread_id = non_empty(&target.thread_id);
    let agent = match non_empty(&target.entity_id) {
        Some(agent_id) => tx
            .get::<v1::Agent>(agent_id)
            .cloned()
            .ok_or_else(not_found)?,
        None => tx
            .rows::<v1::Agent>()
            .values()
            .find(|agent| Some(agent.thread_id.as_str()) == thread_id)
            .cloned()
            .ok_or_else(|| {
                if thread_id.is_some() {
                    not_found()
                } else {
                    invalid()
                }
            })?,
    };
    let agent_id = ref_id(&agent.r#ref);
    let mission_id = mission_of_agent(tx.state(), &agent_id).filter(|m| !m.is_empty());
    if thread_id.is_some_and(|thread| thread != agent.thread_id)
        || non_empty(&target.mission_id)
            .is_some_and(|mission| mission_id.as_deref() != Some(mission))
    {
        return Err(invalid());
    }
    let stored_target = v1::Target {
        environment_id: tx.env.to_owned(),
        mission_id,
        thread_id: Some(agent.thread_id.clone()),
        entity_id: Some(agent_id),
        ..Default::default()
    };
    Ok((agent, stored_target))
}

/// A staged message reference must be a sealed `MessageBody` batch this principal staged for `consumer`.
fn verify_and_preview_message(
    tx: &Tx,
    message: &v1::Ref,
    consumer: &v1::Target,
) -> Result<String, crate::error::Rejection> {
    if message.kind == crate::staging::STAGED_BATCH_KIND {
        let bytes =
            crate::staging::read_sealed(tx, message, v1::StagePurpose::MessageBody, consumer)?;
        let text = String::from_utf8_lossy(&bytes);
        return Ok(truncate_utf8(&text, MAX_QUEUE_PREVIEW).to_owned());
    }
    Ok(truncate_utf8(&message.id, MAX_QUEUE_PREVIEW).to_owned())
}

const MAX_INLINE_EXCERPT: usize = 64 * 1024;
const MAX_QUEUE_PREVIEW: usize = 4096;

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn send(tx: &mut Tx, request: &v1::SendRequest) -> Decision {
    let message = request.message_ref.clone().ok_or_else(invalid)?;
    let (agent, stored_target) = thread_agent(tx, target(&request.meta)?)?;
    let agent_id = ref_id(&agent.r#ref);
    let armed_barrier = tx
        .rows::<v1::Wave>()
        .values()
        .any(|wave| wave.parent_id == agent_id && wave.wake_receipt.is_none());
    let busy = match agent_state(&agent) {
        Some(AgentState::Running | AgentState::NeedsYou | AgentState::Queued) => true,
        Some(AgentState::Waiting) => armed_barrier,
        _ => false,
    };
    let backlog = tx
        .rows::<v1::QueueItem>()
        .values()
        .any(|item| item.thread_id == agent.thread_id && item.claim_id.is_none());
    if busy || backlog {
        return Err(issue(IssueCode::GateBlocked));
    }
    let body_bytes =
        crate::staging::read_sealed(tx, &message, v1::StagePurpose::MessageBody, &stored_target)?;
    let full_text = String::from_utf8(body_bytes).map_err(|_| invalid())?;
    let (text, continuation_ref) = if full_text.len() > MAX_INLINE_EXCERPT {
        (
            truncate_utf8(&full_text, MAX_INLINE_EXCERPT).to_owned(),
            Some(message),
        )
    } else {
        (full_text, None)
    };
    let id = tx.next_id("transcript");
    let ordinal = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0)
        + 1;
    let turn_id = format!("turn-{agent_id}-{ordinal}");
    let item = v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &id, 1)),
        thread_id: agent.thread_id.clone(),
        turn_id: turn_id.clone(),
        ordinal,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
            author_id: tx.actor.to_owned(),
            text,
            continuation_ref,
            author_role: Some(v1::TranscriptSpeakerRole::TranscriptSpeakerOwner as i32),
            author_label: Some("Owner".to_owned()),
        })),
        ..Default::default()
    };
    let result = item.r#ref.clone();
    tx.put(item);
    if let Some(meta) = tx.internal().agents.get_mut(&agent_id) {
        meta.turn_id = turn_id;
        meta.turn_generation += 1;
        meta.turn_settled = false;
    }
    let rev = set_agent_state(tx, &agent_id, AgentState::Running).unwrap_or_default();
    if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id) {
        refresh_mission(tx, &mission_id);
    }
    Ok(Accepted::intent(rev, result))
}

pub(crate) fn queue(tx: &mut Tx, request: &v1::QueueRequest) -> Decision {
    let message = request.message_ref.clone().ok_or_else(invalid)?;
    let (agent, stored_target) = thread_agent(tx, target(&request.meta)?)?;
    let text_preview = verify_and_preview_message(tx, &message, &stored_target)?;
    let id = tx.next_id("queue");
    let order_key = format!("q{:012}", tx.internal_ref().sequence);
    let item = v1::QueueItem {
        r#ref: Some(tx.make_ref("queue", &id, 1)),
        thread_id: agent.thread_id.clone(),
        order_key,
        message_ref: Some(message),
        origin_device: tx.device.to_owned(),
        held: false,
        claim_id: None,
        text_preview,
    };
    let result = item.r#ref.clone();
    tx.put(item);
    Ok(Accepted::completed(1, result))
}

pub(crate) fn edit_queue(tx: &mut Tx, request: &v1::EditQueueRequest) -> Decision {
    use v1::edit_queue_request::Edit;
    let mut item = tx
        .get::<v1::QueueItem>(&request.item_id)
        .cloned()
        .ok_or_else(not_found)?;
    expect_revision(&request.meta, revision(&item.r#ref))?;
    let mission_id = tx
        .rows::<v1::Agent>()
        .iter()
        .find(|(_, agent)| agent.thread_id == item.thread_id)
        .and_then(|(agent_id, _)| mission_of_agent(tx.state(), agent_id))
        .filter(|m| !m.is_empty());
    let stored_target = v1::Target {
        environment_id: tx.env.to_owned(),
        mission_id,
        thread_id: Some(item.thread_id.clone()),
        entity_id: Some(request.item_id.clone()),
        ..Default::default()
    };
    let consumer = target(&request.meta)?;
    let entity_ok = non_empty(&consumer.entity_id).is_none_or(|id| id == request.item_id);
    let thread_ok = non_empty(&consumer.thread_id).is_none_or(|thread| thread == item.thread_id);
    let mission_ok = non_empty(&consumer.mission_id)
        .is_none_or(|mission| stored_target.mission_id.as_deref() == Some(mission));
    if !entity_ok || !thread_ok || !mission_ok {
        return Err(invalid());
    }
    if item.claim_id.is_some() {
        return Err(issue(IssueCode::StaleTurn));
    }
    match request.edit.as_ref().ok_or_else(invalid)? {
        Edit::ReplaceMessageRef(message) => {
            item.text_preview = verify_and_preview_message(tx, message, &stored_target)?;
            item.message_ref = Some(message.clone());
        }
        Edit::SetHeld(held) => item.held = *held,
        Edit::Remove(_) => {
            tx.remove::<v1::QueueItem>(&request.item_id);
            return Ok(Accepted::completed(revision(&item.r#ref) + 1, None));
        }
        Edit::Move(_) => {
            let mut ordered: Vec<v1::QueueItem> = tx
                .rows::<v1::QueueItem>()
                .values()
                .filter(|other| other.thread_id == item.thread_id)
                .cloned()
                .collect();
            ordered.sort_by(|a, b| a.order_key.cmp(&b.order_key));
            ordered.retain(|other| ref_id(&other.r#ref) != request.item_id);
            let position = match request.before_id.as_deref() {
                Some(before) => ordered
                    .iter()
                    .position(|other| ref_id(&other.r#ref) == before)
                    .ok_or_else(not_found)?,
                None => ordered.len(),
            };
            ordered.insert(position, item.clone());
            let mut moved_rev = revision(&item.r#ref);
            let mut moved_ref = item.r#ref.clone();
            for (index, mut other) in ordered.into_iter().enumerate() {
                let key = format!("k{index:012}");
                if other.order_key != key {
                    other.order_key = key;
                    let rev = bump(&mut other.r#ref);
                    if ref_id(&other.r#ref) == request.item_id {
                        moved_rev = rev;
                        moved_ref = other.r#ref.clone();
                    }
                    tx.put(other);
                }
            }
            return Ok(Accepted::completed(moved_rev, moved_ref));
        }
    }
    let rev = bump(&mut item.r#ref);
    let result = item.r#ref.clone();
    tx.put(item);
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn steer(tx: &mut Tx, request: &v1::SteerRequest) -> Decision {
    let (agent, stored_target) = thread_agent(tx, target(&request.meta)?)?;
    let agent_id = ref_id(&agent.r#ref);
    if !matches!(
        agent_state(&agent),
        Some(AgentState::Running | AgentState::Waiting | AgentState::NeedsYou)
    ) {
        return Err(issue(IssueCode::StaleTurn));
    }
    let method: v1::SteerMethod = enum_field("method", request.method)?;
    let current_turn = tx
        .internal_ref()
        .agents
        .get(&agent_id)
        .map(|meta| meta.turn_id.clone())
        .unwrap_or_default();
    if request.turn_id.is_empty() || request.turn_id != current_turn {
        return Err(issue(IssueCode::StaleTurn));
    }
    let promote_id = non_empty(&request.promote_item_id).map(str::to_owned);
    let (full_text, source_ref, promoted_item_id) = match (request.message_ref.clone(), promote_id)
    {
        (Some(_), Some(_)) | (None, None) => return Err(invalid()),
        (None, Some(item_id)) => {
            let item = tx
                .get::<v1::QueueItem>(&item_id)
                .cloned()
                .filter(|queued| queued.thread_id == agent.thread_id)
                .ok_or_else(not_found)?;
            if item.claim_id.is_some() {
                return Err(issue(IssueCode::StaleTurn));
            }
            let text = match item.message_ref.as_ref() {
                Some(msg_ref) if msg_ref.kind == crate::staging::STAGED_BATCH_KIND => {
                    let item_target = v1::Target {
                        entity_id: Some(item_id.clone()),
                        ..stored_target.clone()
                    };
                    let bytes = match crate::staging::read_sealed(
                        tx,
                        msg_ref,
                        v1::StagePurpose::MessageBody,
                        &item_target,
                    ) {
                        Ok(bytes) => bytes,
                        Err(rej) if rej.code() == Some(IssueCode::PermissionDenied) => {
                            crate::staging::read_sealed(
                                tx,
                                msg_ref,
                                v1::StagePurpose::MessageBody,
                                &stored_target,
                            )?
                        }
                        Err(rej) => return Err(rej),
                    };
                    String::from_utf8(bytes).map_err(|_| invalid())?
                }
                _ if !item.text_preview.is_empty() => item.text_preview.clone(),
                Some(msg_ref) if !msg_ref.id.is_empty() => msg_ref.id.clone(),
                _ => return Err(invalid()),
            };
            (text, item.message_ref, Some(item_id))
        }
        (Some(msg_ref), None) => {
            let body_bytes = crate::staging::read_sealed(
                tx,
                &msg_ref,
                v1::StagePurpose::MessageBody,
                &stored_target,
            )?;
            let text = String::from_utf8(body_bytes).map_err(|_| invalid())?;
            (text, Some(msg_ref), None)
        }
    };
    let turn_generation = {
        let meta = tx.internal().agents.entry(agent_id.clone()).or_default();
        if method == v1::SteerMethod::SafeRestart {
            meta.turn_generation += 1;
            meta.turn_settled = false;
        }
        meta.turn_generation
    };
    let (text, continuation_ref) = if full_text.len() > MAX_INLINE_EXCERPT {
        (
            truncate_utf8(&full_text, MAX_INLINE_EXCERPT).to_owned(),
            source_ref,
        )
    } else {
        (full_text.clone(), None)
    };
    let ordinal = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0)
        + 1;
    let id = tx.next_id("transcript");
    let item = v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &id, 1)),
        thread_id: agent.thread_id.clone(),
        turn_id: current_turn.clone(),
        wave_id: agent.wave_id.clone().unwrap_or_default(),
        ordinal,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
            author_id: tx.actor.to_owned(),
            text,
            continuation_ref,
            author_role: Some(v1::TranscriptSpeakerRole::TranscriptSpeakerOwner as i32),
            author_label: Some("Owner".to_owned()),
        })),
    };
    let result = item.r#ref.clone();
    let command_id = tx
        .request_id
        .map(str::to_owned)
        .unwrap_or_else(|| tx.next_id("steer"));
    let target_bytes = request
        .meta
        .as_ref()
        .and_then(|m| m.target.as_ref())
        .map(Message::encode_to_vec)
        .unwrap_or_default();
    let result_ref_bytes = result
        .as_ref()
        .map(Message::encode_to_vec)
        .unwrap_or_default();
    let actor = tx.actor.to_owned();
    let device_id = (!tx.device.is_empty())
        .then(|| tx.device.to_owned())
        .or_else(|| request.meta.as_ref().map(|m| m.device_id.clone()))
        .unwrap_or_default();
    let intent_key = steer_intent_key(&agent_id, &actor, &device_id, &command_id);
    let payload = AgentOutboxPayload::Steer {
        agent_id: agent_id.clone(),
        thread_id: agent.thread_id,
        turn_id: current_turn,
        turn_generation,
        method: method as i32,
        payload_text: full_text,
        promoted_item_id: promoted_item_id.clone(),
        command_id: command_id.clone(),
        actor,
        device_id,
        target_bytes,
        result_ref_bytes,
        revision: turn_generation,
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|_| issue(IssueCode::Unsupported))?;
    // Persist the promoted payload in the durable outbox and claim the queue item until runtime ack.
    tx.enqueue(
        intent_key,
        OUTBOX_KIND_STEER,
        ("agents", &agent_id),
        payload_bytes,
    );
    if let Some(item_id) = promoted_item_id
        && let Some(mut promoted_item) = tx.get::<v1::QueueItem>(&item_id).cloned()
    {
        let next_rev = revision(&promoted_item.r#ref) + 1;
        promoted_item.r#ref = Some(tx.make_ref("queue", &item_id, next_rev));
        promoted_item.claim_id = Some(command_id);
        tx.put(promoted_item);
    }
    tx.put(item);
    Ok(Accepted::intent(turn_generation, result))
}

pub(crate) fn answer_request(tx: &mut Tx, request: &v1::AnswerRequestRequest) -> Decision {
    let mut owner_request = tx
        .get::<v1::OwnerRequest>(&request.request_id)
        .cloned()
        .ok_or_else(not_found)?;
    if owner_request.resolution.is_some() {
        let winner = owner_request.r#ref.clone().unwrap_or_default();
        return Err(conflict_with(IssueCode::RevisionConflict, winner));
    }
    expect_revision(&request.meta, revision(&owner_request.r#ref))?;
    let answer = request.answer.clone().ok_or_else(invalid)?;
    match (&owner_request.body, &answer.answer) {
        (
            Some(v1::owner_request::Body::Decision(decision)),
            Some(v1::request_answer::Answer::OptionKey(key)),
        ) => {
            if !decision
                .options
                .iter()
                .any(|option| &option.option_key == key)
            {
                return Err(invalid());
            }
        }
        (_, Some(v1::request_answer::Answer::Approval(raw))) => {
            let _: v1::ApprovalDecision = enum_field("answer.approval", Some(*raw))?;
        }
        (_, Some(_)) => {}
        (_, None) => return Err(invalid()),
    }
    owner_request.resolution = Some(v1::RequestResolution {
        actor_id: tx.actor.to_owned(),
        device_id: tx.device.to_owned(),
        resolved_at: Some(ts(tx.now)),
        answer: Some(answer),
    });
    let rev = bump(&mut owner_request.r#ref);
    let source = owner_request.source_id.clone();
    let result = owner_request.r#ref.clone();
    tx.put(owner_request);
    let still_blocked = tx
        .rows::<v1::OwnerRequest>()
        .values()
        .any(|other| other.source_id == source && other.blocking && other.resolution.is_none());
    if !still_blocked
        && tx
            .get::<v1::Agent>(&source)
            .is_some_and(|agent| agent_state(agent) == Some(AgentState::NeedsYou))
    {
        set_agent_state(tx, &source, AgentState::Running);
    }
    if let Some(mission_id) = mission_of_agent(tx.state(), &source) {
        refresh_mission(tx, &mission_id);
    }
    Ok(Accepted::completed(rev, result))
}

pub(crate) fn update_todo(tx: &mut Tx, request: &v1::UpdateTodoRequest) -> Decision {
    use v1::{TodoAction, TodoState};
    let mut todo = tx
        .get::<v1::Todo>(&request.todo_id)
        .cloned()
        .ok_or_else(not_found)?;
    expect_revision(&request.meta, revision(&todo.r#ref))?;
    let action: TodoAction = enum_field("action", request.action)?;
    let current: TodoState = enum_field("todo.state", todo.state)?;
    let next = match (action, current) {
        (TodoAction::Start, TodoState::Pending | TodoState::Blocked) => TodoState::InProgress,
        (TodoAction::Complete, TodoState::Pending | TodoState::InProgress) => TodoState::Done,
        (TodoAction::Block, TodoState::Pending | TodoState::InProgress) => {
            if request.reason.as_deref().unwrap_or_default().is_empty() {
                return Err(invalid());
            }
            TodoState::Blocked
        }
        (TodoAction::Unblock, TodoState::Blocked) => TodoState::Pending,
        (TodoAction::Cancel, TodoState::Pending | TodoState::InProgress | TodoState::Blocked) => {
            TodoState::Cancelled
        }
        (TodoAction::Reopen, TodoState::Done | TodoState::Cancelled) => TodoState::Pending,
        _ => return Err(issue(IssueCode::GateBlocked)),
    };
    todo.state = Some(next as i32);
    todo.reason = request.reason.clone();
    todo.unblock_when = request.unblock_when.clone();
    let rev = bump(&mut todo.r#ref);
    let result = todo.r#ref.clone();
    tx.put(todo);
    Ok(Accepted::completed(rev, result))
}

fn stop_one(tx: &mut Tx, agent_id: &str) -> Result<bool, crate::error::Rejection> {
    let Some(agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return Ok(false);
    };
    if matches!(
        agent_state(&agent),
        Some(AgentState::Done | AgentState::Failed | AgentState::Stopped)
    ) {
        return Ok(false);
    }
    set_agent_state(tx, agent_id, AgentState::Stopped);
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.explicit_stop = true;
    }
    let held: Vec<v1::QueueItem> = tx
        .rows::<v1::QueueItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id && !item.held)
        .cloned()
        .collect();
    for mut item in held {
        item.held = true;
        bump(&mut item.r#ref);
        tx.put(item);
    }
    scheduler::release_pin(tx, agent_id, v1::RouteEventKind::Stopped, "explicit_stop")?;
    Ok(true)
}

pub(crate) fn descendants(state: &DaemonState, root_id: &str) -> Vec<(String, u32)> {
    let mut children: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    for (id, agent) in &state.tables.agents {
        if let Some(parent) = agent.parent_id.as_deref() {
            children.entry(parent).or_default().push(id.as_str());
        }
    }
    let mut out = vec![(root_id.to_owned(), 0)];
    let mut index = 0;
    while index < out.len() {
        let (id, depth) = out[index].clone();
        if let Some(kids) = children.get(id.as_str()) {
            for kid in kids {
                out.push(((*kid).to_owned(), depth + 1));
            }
        }
        index += 1;
    }
    out
}

pub(crate) fn stop_agent(tx: &mut Tx, request: &v1::StopAgentRequest) -> Decision {
    let agent_id = agent_target(&request.meta)?;
    let agent = tx
        .get::<v1::Agent>(&agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let current_turn = tx
        .internal_ref()
        .agents
        .get(&agent_id)
        .map(|meta| meta.turn_id.clone())
        .unwrap_or_default();
    if !request.turn_id.is_empty() && !current_turn.is_empty() && request.turn_id != current_turn {
        return Err(issue(IssueCode::StaleTurn));
    }
    stop_one(tx, &agent_id)?;
    if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id) {
        refresh_mission(tx, &mission_id);
    }
    let rev = tx
        .get::<v1::Agent>(&agent_id)
        .map(|a| revision(&a.r#ref))
        .unwrap_or(revision(&agent.r#ref));
    Ok(Accepted::completed(rev, agent.r#ref))
}

pub(crate) fn stop_subtree(tx: &mut Tx, request: &v1::StopSubtreeRequest) -> Decision {
    let scope = request.scope_ref.clone().ok_or_else(invalid)?;
    if tx.get::<v1::Agent>(&scope.id).is_none() {
        return Err(not_found());
    }
    let members = descendants(tx.state(), &scope.id);
    let mut stopped = 0u64;
    for (id, _) in &members {
        if stop_one(tx, id)? {
            stopped += 1;
        }
    }
    if let Some(mission_id) = mission_of_agent(tx.state(), &scope.id) {
        refresh_mission(tx, &mission_id);
    }
    Ok(Accepted::completed(stopped, Some(scope)))
}

pub(crate) fn stop_all(tx: &mut Tx, request: &v1::StopAllRequest) -> Decision {
    let scope = request.scope_ref.clone().ok_or_else(invalid)?;
    if !matches!(scope.kind.as_str(), "mission" | "missions")
        || tx.get::<v1::Mission>(&scope.id).is_none()
    {
        return Err(invalid());
    }
    let members: Vec<String> = tx
        .internal_ref()
        .agents
        .iter()
        .filter(|(_, meta)| meta.mission_id == scope.id)
        .map(|(id, _)| id.clone())
        .collect();
    let mut stopped = 0u64;
    for id in &members {
        if stop_one(tx, id)? {
            stopped += 1;
        }
    }
    refresh_mission(tx, &scope.id);
    Ok(Accepted::completed(stopped, Some(scope)))
}

pub(crate) fn resume_agent(tx: &mut Tx, request: &v1::ResumeAgentRequest) -> Decision {
    let agent_id = agent_target(&request.meta)?;
    let agent = tx
        .get::<v1::Agent>(&agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    if agent_state(&agent) != Some(AgentState::Stopped) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let mission_id = mission_of_agent(tx.state(), &agent_id).unwrap_or_default();
    if tx
        .get::<v1::Mission>(&mission_id)
        .is_some_and(|mission| pause_phase(mission) != v1::PausePhase::Live)
    {
        return Err(issue(IssueCode::GateBlocked));
    }
    let rev = set_agent_state(tx, &agent_id, AgentState::Running).unwrap_or_default();
    scheduler::continue_turn(tx, &agent_id);
    if let Some(meta) = tx.internal().agents.get_mut(&agent_id) {
        meta.explicit_stop = false;
        meta.recovery_paused = false;
    }
    refresh_mission(tx, &mission_id);
    Ok(Accepted::intent(rev, agent.r#ref))
}

pub(crate) fn restart_agent(tx: &mut Tx, request: &v1::RestartAgentRequest) -> Decision {
    let agent_id = agent_target(&request.meta)?;
    let agent = tx
        .get::<v1::Agent>(&agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let policy: v1::ContextPolicy = enum_field("context_policy", request.context_policy)?;
    let mission_id = mission_of_agent(tx.state(), &agent_id).unwrap_or_default();
    if tx
        .get::<v1::Mission>(&mission_id)
        .is_some_and(|mission| pause_phase(mission) != v1::PausePhase::Live)
    {
        return Err(issue(IssueCode::GateBlocked));
    }
    let ordinal = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0)
        + 1;
    let turn_id = tx.next_id(&format!("turn-{agent_id}"));
    let marker_id = tx.next_id("marker");
    let item_id = tx.next_id("transcript");
    let policy_label = match policy {
        v1::ContextPolicy::Keep => "keep",
        v1::ContextPolicy::Compact => "compact",
        v1::ContextPolicy::Fresh => "fresh",
    };
    let turn_generation = {
        let meta = tx.internal().agents.entry(agent_id.clone()).or_default();
        meta.explicit_stop = false;
        meta.recovery_paused = false;
        meta.turn_generation += 1;
        meta.turn_id = turn_id.clone();
        meta.turn_settled = false;
        meta.turn_generation
    };
    let thread_id = agent.thread_id.clone();
    tx.put(v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &item_id, 1)),
        thread_id: agent.thread_id,
        turn_id: turn_id.clone(),
        wave_id: agent.wave_id.unwrap_or_default(),
        ordinal,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Marker(v1::MarkerNotice {
            marker_id,
            label: format!("restarted:{policy_label}"),
        })),
    });
    let rev = set_agent_state(tx, &agent_id, AgentState::Running).unwrap_or_default();
    if !mission_id.is_empty() {
        refresh_mission(tx, &mission_id);
    }
    let result = tx.get::<v1::Agent>(&agent_id).and_then(|a| a.r#ref.clone());
    let command_id = tx
        .request_id
        .map(str::to_owned)
        .unwrap_or_else(|| tx.next_id("restart"));
    let target_bytes = request
        .meta
        .as_ref()
        .and_then(|m| m.target.as_ref())
        .map(Message::encode_to_vec)
        .unwrap_or_default();
    let result_ref_bytes = result
        .as_ref()
        .map(Message::encode_to_vec)
        .unwrap_or_default();
    let actor = tx.actor.to_owned();
    let device_id = (!tx.device.is_empty())
        .then(|| tx.device.to_owned())
        .or_else(|| request.meta.as_ref().map(|m| m.device_id.clone()))
        .unwrap_or_default();
    let intent_key = restart_intent_key(&agent_id, &actor, &device_id, &command_id);
    let payload = AgentOutboxPayload::RestartAgent {
        agent_id: agent_id.clone(),
        thread_id,
        turn_id,
        turn_generation,
        context_policy: policy as i32,
        command_id: command_id.clone(),
        actor,
        device_id,
        target_bytes,
        result_ref_bytes,
        revision: rev,
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|_| issue(IssueCode::Unsupported))?;
    tx.enqueue(
        intent_key,
        OUTBOX_KIND_RESTART_AGENT,
        ("agents", &agent_id),
        payload_bytes,
    );
    Ok(Accepted::intent(rev, result))
}

fn load_claimed_agent_outbox(
    tx: &mut Tx,
) -> Result<Vec<ClaimedAgentIntent>, crate::error::Rejection> {
    let rows: Vec<(String, Vec<u8>, i64)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT intent_key, payload, claim_generation FROM outbox
                 WHERE kind IN (?1, ?2) AND state = 'claimed'
                 ORDER BY created_cursor ASC, intent_key ASC",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        let mapped = stmt
            .query_map(
                params![OUTBOX_KIND_STEER, OUTBOX_KIND_RESTART_AGENT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        mapped
            .collect::<Result<_, _>>()
            .map_err(|_| issue(IssueCode::Unsupported))?
    };
    rows.into_iter()
        .filter(|(intent_key, _, _)| {
            !tx.internal_ref()
                .uncertain_outbox_intents
                .contains_key(intent_key)
        })
        .map(|(intent_key, payload_bytes, current_gen)| {
            decode_claimed_intent(intent_key, current_gen.max(0) as u64, &payload_bytes)
        })
        .collect()
}

fn decode_claimed_intent(
    intent_key: String,
    claim_generation: u64,
    payload_bytes: &[u8],
) -> Result<ClaimedAgentIntent, crate::error::Rejection> {
    let payload: AgentOutboxPayload =
        serde_json::from_slice(payload_bytes).map_err(|_| invalid())?;
    let decode_target = |bytes: &[u8]| {
        (!bytes.is_empty())
            .then(|| v1::Target::decode(bytes).ok())
            .flatten()
    };
    let decode_ref = |bytes: &[u8]| {
        (!bytes.is_empty())
            .then(|| v1::Ref::decode(bytes).ok())
            .flatten()
    };
    match payload {
        AgentOutboxPayload::Steer {
            agent_id,
            thread_id,
            turn_id,
            turn_generation,
            method,
            payload_text,
            promoted_item_id,
            command_id,
            actor,
            device_id,
            target_bytes,
            result_ref_bytes,
            revision,
        } => {
            let method = v1::SteerMethod::try_from(method).map_err(|_| invalid())?;
            Ok(ClaimedAgentIntent {
                dispatch: AgentDispatch {
                    intent_key,
                    claim_generation,
                    agent_id,
                    thread_id,
                    turn_id,
                    turn_generation,
                    command_id,
                    action: AgentDispatchAction::Steer {
                        method,
                        payload_text,
                        promoted_item_id,
                    },
                },
                actor,
                device_id,
                target: decode_target(&target_bytes),
                result_ref: decode_ref(&result_ref_bytes),
                revision,
            })
        }
        AgentOutboxPayload::RestartAgent {
            agent_id,
            thread_id,
            turn_id,
            turn_generation,
            context_policy,
            command_id,
            actor,
            device_id,
            target_bytes,
            result_ref_bytes,
            revision,
        } => {
            let context_policy =
                v1::ContextPolicy::try_from(context_policy).map_err(|_| invalid())?;
            Ok(ClaimedAgentIntent {
                dispatch: AgentDispatch {
                    intent_key,
                    claim_generation,
                    agent_id,
                    thread_id,
                    turn_id,
                    turn_generation,
                    command_id,
                    action: AgentDispatchAction::RestartAgent { context_policy },
                },
                actor,
                device_id,
                target: decode_target(&target_bytes),
                result_ref: decode_ref(&result_ref_bytes),
                revision,
            })
        }
    }
}

fn claim_pending_agent_outbox(
    tx: &mut Tx,
) -> Result<Vec<ClaimedAgentIntent>, crate::error::Rejection> {
    let rows: Vec<(String, Vec<u8>, i64)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT intent_key, payload, claim_generation FROM outbox
                 WHERE kind IN (?1, ?2) AND state = 'pending'
                 ORDER BY created_cursor ASC, intent_key ASC",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        let mapped = stmt
            .query_map(
                params![OUTBOX_KIND_STEER, OUTBOX_KIND_RESTART_AGENT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        mapped
            .collect::<Result<_, _>>()
            .map_err(|_| issue(IssueCode::Unsupported))?
    };
    let mut claimed = Vec::with_capacity(rows.len());
    for (intent_key, payload_bytes, current_gen) in rows {
        let next_gen = (current_gen.max(0) as u64) + 1;
        let updated = tx
            .sql
            .execute(
                "UPDATE outbox SET state = 'claimed', claim_generation = ?2
                 WHERE intent_key = ?1 AND state = 'pending'",
                params![intent_key, next_gen as i64],
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        if updated == 0 {
            continue;
        }
        claimed.push(decode_claimed_intent(intent_key, next_gen, &payload_bytes)?);
    }
    Ok(claimed)
}

fn settle_outbox_receipt(
    tx: &mut Tx,
    actor: String,
    device_id: String,
    receipt: v1::Receipt,
) -> Result<(), crate::error::Rejection> {
    if receipt.client_request_id.is_empty() || actor.is_empty() {
        return Ok(());
    }
    let resolved_device = if device_id.is_empty() {
        let Some(legacy) = tx
            .resolve_legacy_receipt_device(&actor, &receipt.client_request_id)
            .map_err(|_| issue(IssueCode::Unsupported))?
        else {
            return Ok(());
        };
        legacy
    } else {
        device_id
    };
    tx.settle_receipt(actor, resolved_device, receipt);
    Ok(())
}

impl AkortDaemon {
    /// Claimed agent outbox intents durably fenced as uncertain during recovery reconciliation.
    pub fn uncertain_outbox_intents(&self) -> BTreeMap<String, String> {
        self.read(|s| s.internal.uncertain_outbox_intents.clone())
    }

    /// Runs one exclusive reconciliation + drain pass; fails with `FailedPrecondition` if another worker or drain holds ownership.
    pub async fn drain_agent_outbox(
        &self,
        runner: &dyn AgentRunner,
    ) -> Result<AgentOutboxReport, Status> {
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                Status::failed_precondition(
                    "agent outbox drain is already owned by an active worker",
                )
            })?;
        let _guard = OutboxWorkerGuard {
            active: self.active_outbox_workers.clone(),
        };
        self.drain_agent_outbox_owned(runner).await
    }

    async fn drain_agent_outbox_owned(
        &self,
        runner: &dyn AgentRunner,
    ) -> Result<AgentOutboxReport, Status> {
        let mut report = AgentOutboxReport::default();

        // Step 1: reconcile any previously claimed intents by stable intent_key before re-dispatching.
        let existing_claimed = self
            .host(load_claimed_agent_outbox)
            .await?
            .map_err(issue_status)?;
        for item in existing_claimed {
            let intent_key = item.dispatch.intent_key.clone();
            let claim_generation = item.dispatch.claim_generation;
            let command_id = item.dispatch.command_id.clone();
            let promoted_item_id = match &item.dispatch.action {
                AgentDispatchAction::Steer {
                    promoted_item_id, ..
                } => promoted_item_id.clone(),
                AgentDispatchAction::RestartAgent { .. } => None,
            };
            let actor = item.actor;
            let device_id = item.device_id;
            let target = item.target;
            let result_ref = item.result_ref;
            let revision = item.revision;
            match runner.reconcile(&intent_key).await {
                Ok(ReconcileOutcome::Confirmed(ack)) if !ack.runtime_ack_id.trim().is_empty() => {
                    let settled = self
                        .host(move |tx| {
                            let updated = tx
                                .sql
                                .execute(
                                    "UPDATE outbox SET state = 'done'
                                     WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                                    params![intent_key, claim_generation as i64],
                                )
                                .map_err(|_| issue(IssueCode::Unsupported))?;
                            if updated == 1 {
                                if let Some(qid) = promoted_item_id
                                    && tx
                                        .get::<v1::QueueItem>(&qid)
                                        .is_some_and(|q| q.claim_id.as_deref() == Some(command_id.as_str()))
                                {
                                    tx.remove::<v1::QueueItem>(&qid);
                                }
                                settle_outbox_receipt(
                                    tx,
                                    actor,
                                    device_id,
                                    v1::Receipt {
                                        client_request_id: command_id,
                                        target,
                                        phase: Some(v1::ReceiptPhase::Completed as i32),
                                        revision,
                                        result: result_ref,
                                        ..Default::default()
                                    },
                                )?;
                            }
                            Ok(updated == 1)
                        })
                        .await?
                        .map_err(issue_status)?;
                    if settled {
                        report.settled += 1;
                    }
                }
                Ok(ReconcileOutcome::NotExecuted) => {
                    self.host(move |tx| {
                        tx.sql
                            .execute(
                                "UPDATE outbox SET state = 'pending'
                                 WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                                params![intent_key, claim_generation as i64],
                            )
                            .map_err(|_| issue(IssueCode::Unsupported))?;
                        Ok(())
                    })
                    .await?
                    .map_err(issue_status)?;
                }
                Ok(ReconcileOutcome::Confirmed(_)) => {
                    let fenced = self
                        .host(move |tx| {
                            let still_claimed: bool = tx
                                .sql
                                .query_row(
                                    "SELECT EXISTS(SELECT 1 FROM outbox WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2)",
                                    params![intent_key, claim_generation as i64],
                                    |row| row.get::<_, i64>(0).map(|v| v != 0),
                                )
                                .map_err(|_| issue(IssueCode::Unsupported))?;
                            if still_claimed {
                                tx.internal().uncertain_outbox_intents.insert(
                                    intent_key,
                                    "reconciliation returned empty runtime acknowledgment".into(),
                                );
                            }
                            Ok(still_claimed)
                        })
                        .await?
                        .map_err(issue_status)?;
                    if fenced {
                        report.uncertain += 1;
                    }
                }
                Ok(ReconcileOutcome::Uncertain(reason)) | Err(DispatchError::Permanent(reason)) => {
                    let fenced = self
                        .host(move |tx| {
                            let still_claimed: bool = tx
                                .sql
                                .query_row(
                                    "SELECT EXISTS(SELECT 1 FROM outbox WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2)",
                                    params![intent_key, claim_generation as i64],
                                    |row| row.get::<_, i64>(0).map(|v| v != 0),
                                )
                                .map_err(|_| issue(IssueCode::Unsupported))?;
                            if still_claimed {
                                tx.internal()
                                    .uncertain_outbox_intents
                                    .insert(intent_key, reason);
                            }
                            Ok(still_claimed)
                        })
                        .await?
                        .map_err(issue_status)?;
                    if fenced {
                        report.uncertain += 1;
                    }
                }
                Err(DispatchError::Transient(_)) => {
                    report.retryable += 1;
                }
            }
        }

        // Step 2: claim pending intents under a fresh generation and dispatch.
        let claimed = self
            .host(claim_pending_agent_outbox)
            .await?
            .map_err(issue_status)?;
        report.claimed = claimed.len();
        for item in claimed {
            let intent_key = item.dispatch.intent_key.clone();
            let claim_generation = item.dispatch.claim_generation;
            let command_id = item.dispatch.command_id.clone();
            let promoted_item_id = match &item.dispatch.action {
                AgentDispatchAction::Steer {
                    promoted_item_id, ..
                } => promoted_item_id.clone(),
                AgentDispatchAction::RestartAgent { .. } => None,
            };
            let actor = item.actor;
            let device_id = item.device_id;
            let target = item.target;
            let result_ref = item.result_ref;
            let revision = item.revision;
            let dispatch_result = match runner.dispatch(item.dispatch).await {
                Ok(ack) if !ack.runtime_ack_id.trim().is_empty() => Ok(ack),
                Ok(_) => Err(DispatchError::Permanent(
                    "runner returned empty runtime acknowledgment".into(),
                )),
                Err(error) => Err(error),
            };
            match dispatch_result {
                Ok(_ack) => {
                    let settled = self
                        .host(move |tx| {
                            let updated = tx
                                .sql
                                .execute(
                                    "UPDATE outbox SET state = 'done'
                                     WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                                    params![intent_key, claim_generation as i64],
                                )
                                .map_err(|_| issue(IssueCode::Unsupported))?;
                            if updated == 1 {
                                if let Some(qid) = promoted_item_id
                                    && tx
                                        .get::<v1::QueueItem>(&qid)
                                        .is_some_and(|q| q.claim_id.as_deref() == Some(command_id.as_str()))
                                {
                                    tx.remove::<v1::QueueItem>(&qid);
                                }
                                settle_outbox_receipt(
                                    tx,
                                    actor,
                                    device_id,
                                    v1::Receipt {
                                        client_request_id: command_id,
                                        target,
                                        phase: Some(v1::ReceiptPhase::Completed as i32),
                                        revision,
                                        result: result_ref,
                                        ..Default::default()
                                    },
                                )?;
                            }
                            Ok(updated == 1)
                        })
                        .await?
                        .map_err(issue_status)?;
                    if settled {
                        report.settled += 1;
                    }
                }
                Err(DispatchError::Transient(_)) => {
                    self.host(move |tx| {
                        tx.sql
                            .execute(
                                "UPDATE outbox SET state = 'pending'
                                 WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                                params![intent_key, claim_generation as i64],
                            )
                            .map_err(|_| issue(IssueCode::Unsupported))?;
                        Ok(())
                    })
                    .await?
                    .map_err(issue_status)?;
                    report.retryable += 1;
                }
                Err(DispatchError::Permanent(_)) => {
                    let failed = self
                        .host(move |tx| {
                            let updated = tx
                                .sql
                                .execute(
                                    "UPDATE outbox SET state = 'done'
                                     WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                                    params![intent_key, claim_generation as i64],
                                )
                                .map_err(|_| issue(IssueCode::Unsupported))?;
                            if updated == 1 {
                                // Restore promoted queue item rank on permanent rejection/failure.
                                if let Some(qid) = promoted_item_id
                                    && let Some(mut q) = tx.get::<v1::QueueItem>(&qid).cloned()
                                    && q.claim_id.as_deref() == Some(command_id.as_str())
                                {
                                    let next_rev = self::revision(&q.r#ref) + 1;
                                    q.r#ref = Some(tx.make_ref("queue", &qid, next_rev));
                                    q.claim_id = None;
                                    tx.put(q);
                                }
                                settle_outbox_receipt(
                                    tx,
                                    actor,
                                    device_id,
                                    v1::Receipt {
                                        client_request_id: command_id,
                                        target,
                                        phase: Some(v1::ReceiptPhase::Failed as i32),
                                        revision: 0,
                                        result: None,
                                        issue: Some(issue(IssueCode::ProviderFailure).into_issue()),
                                        ..Default::default()
                                    },
                                )?;
                            }
                            Ok(updated == 1)
                        })
                        .await?
                        .map_err(issue_status)?;
                    if failed {
                        report.failed += 1;
                    }
                }
            }
        }
        Ok(report)
    }

    /// Spawns the exclusive background outbox worker for this daemon; returns `None` if one is already active.
    pub fn spawn_agent_outbox_worker(
        self: &Arc<Self>,
        runner: Arc<dyn AgentRunner>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(self.spawn_agent_outbox_worker_inner(runner, None))
    }

    pub(crate) fn try_spawn_configured_outbox_worker(
        self: &Arc<Self>,
    ) -> Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)> {
        let runner = self.agent_runner.clone()?;
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = self.spawn_agent_outbox_worker_inner(runner, Some(stop_rx));
        Some((stop_tx, handle))
    }

    fn spawn_agent_outbox_worker_inner(
        self: &Arc<Self>,
        runner: Arc<dyn AgentRunner>,
        mut local_stop: Option<watch::Receiver<bool>>,
    ) -> tokio::task::JoinHandle<()> {
        let daemon = Arc::clone(self);
        let mut daemon_shutdown = self.shutdown_tx.subscribe();
        let guard = OutboxWorkerGuard {
            active: self.active_outbox_workers.clone(),
        };
        tokio::spawn(async move {
            let _guard = guard;
            if worker_stopped(&daemon_shutdown, &local_stop) {
                return;
            }
            let mut retry_delay: Option<Duration> = None;
            loop {
                if worker_stopped(&daemon_shutdown, &local_stop) {
                    break;
                }
                // Arm notify before draining so intents committed mid-drain are never missed.
                let notified = daemon.outbox_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let drained = tokio::select! {
                    biased;
                    _ = wait_worker_stop(&mut daemon_shutdown, &mut local_stop) => break,
                    result = daemon.drain_agent_outbox_owned(runner.as_ref()) => result,
                };
                match drained {
                    Ok(report) => {
                        if report.retryable > 0 {
                            retry_delay = Some(
                                retry_delay
                                    .map(|prev| (prev * 2).min(OUTBOX_RETRY_MAX))
                                    .unwrap_or(OUTBOX_RETRY_INITIAL),
                            );
                        } else {
                            retry_delay = None;
                        }
                    }
                    Err(status) => {
                        if worker_stopped(&daemon_shutdown, &local_stop) {
                            break;
                        }
                        tracing::warn!(%status, "agent outbox drain failed; retrying");
                        retry_delay = Some(
                            retry_delay
                                .map(|prev| (prev * 2).min(OUTBOX_RETRY_MAX))
                                .unwrap_or(OUTBOX_RETRY_INITIAL),
                        );
                    }
                }
                if worker_stopped(&daemon_shutdown, &local_stop) {
                    break;
                }
                match retry_delay {
                    Some(delay) => {
                        tokio::select! {
                            biased;
                            _ = wait_worker_stop(&mut daemon_shutdown, &mut local_stop) => break,
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(delay) => {}
                        }
                    }
                    None => {
                        tokio::select! {
                            biased;
                            _ = wait_worker_stop(&mut daemon_shutdown, &mut local_stop) => break,
                            _ = &mut notified => {}
                        }
                    }
                }
            }
        })
    }
}

pub(crate) fn set_watcher(tx: &mut Tx, request: &v1::SetWatcherRequest) -> Decision {
    let action: v1::WatcherAction = enum_field("action", request.action)?;
    let entity = non_empty(&target(&request.meta)?.entity_id).map(str::to_owned);
    let rule = request
        .rule_ref
        .as_ref()
        .map(|r| r.id.as_str())
        .filter(|id| !id.is_empty());
    let watcher_id = entity
        .as_deref()
        .and_then(|id| {
            if tx.get::<v1::Watcher>(id).is_some() {
                Some(id.to_owned())
            } else {
                tx.rows::<v1::Watcher>()
                    .iter()
                    .find(|(_, watcher)| watcher.root_id == id)
                    .map(|(wid, _)| wid.clone())
            }
        })
        .or_else(|| {
            rule.and_then(|rid| {
                tx.rows::<v1::Watcher>()
                    .iter()
                    .find(|(_, watcher)| ref_id(&watcher.rule_ref) == rid)
                    .map(|(wid, _)| wid.clone())
            })
        })
        .ok_or_else(not_found)?;
    let mut watcher = tx
        .get::<v1::Watcher>(&watcher_id)
        .cloned()
        .ok_or_else(not_found)?;
    let agent_id = watcher.root_id.clone();
    let next_state = match action {
        v1::WatcherAction::Enable => AgentState::Waiting,
        v1::WatcherAction::Disable | v1::WatcherAction::Remove => AgentState::Stopped,
    };
    let (rev, result) = if action == v1::WatcherAction::Remove {
        tx.remove::<v1::Watcher>(&watcher_id);
        if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id).filter(|m| !m.is_empty())
        {
            let rule_id = ref_id(&watcher.rule_ref);
            let internal = tx.internal();
            internal
                .removed_watcher_missions
                .insert(watcher_id.clone(), mission_id);
            internal.removed_watcher_targets.insert(
                watcher_id.clone(),
                crate::state::RemovedWatcherTarget {
                    root_id: agent_id.clone(),
                    rule_id,
                },
            );
        }
        let rev = revision(&watcher.r#ref) + 1;
        tx.emit(v1::event::Change::Invalidated(tx.make_ref(
            "watchers",
            &watcher_id,
            rev,
        )));
        (rev, watcher.r#ref)
    } else {
        let internal = tx.internal();
        internal.removed_watcher_missions.remove(&watcher_id);
        internal.removed_watcher_targets.remove(&watcher_id);
        watcher.enabled = action == v1::WatcherAction::Enable;
        let rev = bump(&mut watcher.r#ref);
        let result = watcher.r#ref.clone();
        tx.put(watcher);
        (rev, result)
    };
    set_agent_state(tx, &agent_id, next_state);
    if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id) {
        refresh_mission(tx, &mission_id);
    }
    Ok(Accepted::completed(rev, result))
}

fn has_unreachable_participant(tx: &Tx, mission_id: &str) -> bool {
    tx.internal_ref().agents.iter().any(|(id, meta)| {
        meta.mission_id == mission_id
            && tx.get::<v1::Agent>(id).is_some_and(|agent| {
                !matches!(
                    agent_state(agent),
                    Some(AgentState::Done | AgentState::Failed | AgentState::Stopped)
                ) && tx
                    .get::<v1::Environment>(&agent.execution_environment_id)
                    .is_some_and(|env| env.stale_since.is_some())
            })
    })
}

pub(crate) fn reconcile_pause_pending(tx: &mut Tx) -> Vec<v1::Mission> {
    let pending_ids: Vec<String> = tx
        .rows::<v1::Mission>()
        .iter()
        .filter(|(id, mission)| {
            pause_phase(mission) == v1::PausePhase::PausePending
                && !has_unreachable_participant(tx, id)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let mut paused = Vec::with_capacity(pending_ids.len());
    for mission_id in pending_ids {
        let Some(mut mission) = tx.get::<v1::Mission>(&mission_id).cloned() else {
            continue;
        };
        mission.pause_phase = Some(v1::PausePhase::Paused as i32);
        let rev = bump(&mut mission.r#ref);
        if let Some(owner) = tx.internal().missions.get_mut(&mission_id) {
            let owner_epoch = owner.owner_epoch;
            owner.checkpoint = Some(crate::state::MissionCheckpoint {
                checkpoint_id: format!("ckpt-{mission_id}-{rev}"),
                mission_revision: rev,
                owner_epoch,
            });
        }
        tx.put(mission.clone());
        paused.push(mission);
    }
    paused
}

fn set_pause(tx: &mut Tx, meta_field: &Option<v1::CommandMeta>, pause: bool) -> Decision {
    let mission_id = required(target(meta_field)?.mission_id.as_ref())?;
    let mut mission = tx
        .get::<v1::Mission>(&mission_id)
        .cloned()
        .ok_or_else(not_found)?;
    expect_revision(meta_field, revision(&mission.r#ref))?;
    let next = match (pause, pause_phase(&mission)) {
        (true, v1::PausePhase::Live | v1::PausePhase::Resuming) => {
            if has_unreachable_participant(tx, &mission_id) {
                v1::PausePhase::PausePending
            } else {
                v1::PausePhase::Paused
            }
        }
        (false, v1::PausePhase::Paused | v1::PausePhase::PausePending) => v1::PausePhase::Live,
        _ => return Err(issue(IssueCode::GateBlocked)),
    };
    mission.pause_phase = Some(next as i32);
    let rev = bump(&mut mission.r#ref);
    let result = mission.r#ref.clone();
    tx.put(mission);
    if let Some(owner) = tx.internal().missions.get_mut(&mission_id) {
        let owner_epoch = owner.owner_epoch;
        owner.checkpoint =
            (next == v1::PausePhase::Paused).then(|| crate::state::MissionCheckpoint {
                checkpoint_id: format!("ckpt-{mission_id}-{rev}"),
                mission_revision: rev,
                owner_epoch,
            });
    }
    if next == v1::PausePhase::PausePending {
        Ok(Accepted::intent(rev, result))
    } else {
        Ok(Accepted::completed(rev, result))
    }
}

pub(crate) fn pause_tree(tx: &mut Tx, request: &v1::PauseTreeRequest) -> Decision {
    set_pause(tx, &request.meta, true)
}

pub(crate) fn resume_tree(tx: &mut Tx, request: &v1::ResumeTreeRequest) -> Decision {
    set_pause(tx, &request.meta, false)
}

fn hit(
    kind: v1::SearchKind,
    reference: Option<v1::Ref>,
    label: &str,
    breadcrumb: &str,
    host: &str,
) -> v1::SearchHit {
    v1::SearchHit {
        r#ref: reference,
        kind: Some(kind as i32),
        label: label.to_owned(),
        breadcrumb: breadcrumb.to_owned(),
        host_id: host.to_owned(),
        ..Default::default()
    }
}

/// ⌘K: rank exact ID, then label prefix, then substring; ties by kind and immutable ID.
pub(crate) fn search(
    state: &DaemonState,
    env: &str,
    query: &str,
    kinds: &[v1::SearchKind],
) -> Vec<(String, v1::SearchHit)> {
    use v1::SearchKind as K;
    let wanted = |kind: K| kinds.is_empty() || kinds.contains(&kind);
    let mut candidates: Vec<v1::SearchHit> = Vec::new();
    if wanted(K::Mission) {
        for mission in state.tables.missions.values() {
            candidates.push(hit(
                K::Mission,
                mission.r#ref.clone(),
                &mission.title,
                "Missions",
                env,
            ));
        }
    }
    if wanted(K::Agent) {
        for agent in state.tables.agents.values() {
            let mut row = hit(
                K::Agent,
                agent.r#ref.clone(),
                &agent.title,
                "Agents",
                &agent.execution_environment_id,
            );
            row.role_key = Some(agent.role_key.clone());
            row.state = agent.state;
            candidates.push(row);
        }
    }
    if wanted(K::Request) {
        for request in state.tables.requests.values() {
            let label = match &request.body {
                Some(v1::owner_request::Body::Decision(body)) => body.question.clone(),
                Some(v1::owner_request::Body::Approval(body)) => body.summary.clone(),
                Some(v1::owner_request::Body::Escalation(body)) => body.question.clone(),
                Some(v1::owner_request::Body::FailedCi(body)) => body.check_name.clone(),
                Some(v1::owner_request::Body::Grant(body)) => body.reason.clone(),
                None => String::new(),
            };
            candidates.push(hit(
                K::Request,
                request.r#ref.clone(),
                &label,
                "Needs you",
                env,
            ));
        }
    }
    if wanted(K::Pr) {
        for pr in state.tables.prs.values() {
            let label = format!("#{} {}", pr.number, pr.branch);
            candidates.push(hit(K::Pr, pr.r#ref.clone(), &label, &pr.repo_id, env));
        }
    }
    if wanted(K::Harness) {
        for harness in state.tables.harnesses.values() {
            candidates.push(hit(
                K::Harness,
                harness.r#ref.clone(),
                &harness.label,
                "Harnesses",
                env,
            ));
        }
    }
    if wanted(K::Model) {
        for model in state.tables.models.values() {
            candidates.push(hit(
                K::Model,
                model.r#ref.clone(),
                &model.label,
                &model.harness_key,
                &model.host_environment_id,
            ));
        }
    }
    if wanted(K::Pool) {
        for pool in state.tables.pools.values() {
            candidates.push(hit(
                K::Pool,
                pool.r#ref.clone(),
                &pool.label,
                &pool.harness_key,
                env,
            ));
        }
    }
    if wanted(K::Account) {
        for account in state.tables.accounts.values() {
            candidates.push(hit(
                K::Account,
                account.r#ref.clone(),
                &account.label,
                &account.harness_key,
                env,
            ));
        }
    }
    let needle = query.trim().to_lowercase();
    let mut ranked: Vec<(String, v1::SearchHit)> = candidates
        .into_iter()
        .filter_map(|row| {
            let id = ref_id(&row.r#ref);
            let label = row.label.to_lowercase();
            let rank = if needle.is_empty() {
                3
            } else if id.to_lowercase() == needle {
                0
            } else if label.starts_with(&needle) {
                1
            } else if label.contains(&needle) || row.breadcrumb.to_lowercase().contains(&needle) {
                2
            } else {
                return None;
            };
            let kind = row.kind.unwrap_or_default();
            Some((format!("{rank}|{kind:02}|{label}|{id}"), row))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    ranked
}

#[cfg(test)]
mod tests {
    use super::{restart_intent_key, steer_intent_key};

    #[test]
    fn intent_keys_are_unambiguous_with_colons() {
        assert_ne!(
            steer_intent_key("agent-1", "a:b", "c", "cmd-1"),
            steer_intent_key("agent-1", "a", "b:c", "cmd-1"),
        );
        assert_ne!(
            restart_intent_key("agent-1", "a:b", "c", "cmd-1"),
            restart_intent_key("agent-1", "a", "b:c", "cmd-1"),
        );
        assert_ne!(
            steer_intent_key("a:b", "c", "dev-1", "cmd-1"),
            steer_intent_key("a", "b:c", "dev-1", "cmd-1"),
        );
        assert_ne!(
            restart_intent_key("agent-1", "actor", "a:b", "c"),
            restart_intent_key("agent-1", "actor", "a", "b:c"),
        );
        assert_ne!(
            steer_intent_key("1:a", "b", "", ""),
            steer_intent_key("", "1:a", "b", ""),
        );
        assert_ne!(
            steer_intent_key("agent-1", "a:b", "c", "cmd-1"),
            restart_intent_key("agent-1", "a:b", "c", "cmd-1"),
        );
    }
}
