//! Mission, tree and queue decisions plus ⌘K search. Pure functions of the projection and the command.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use akort_proto::v1;
use akort_proto::v1::{AgentState, IssueCode};
use prost::Message;
use rusqlite::{OptionalExtension, params};
use tokio::sync::watch;
use tonic::Status;

use crate::Io;
use crate::clock::ts;
use crate::daemon::AkortDaemon;
use crate::error::{conflict_with, invalid, issue, issue_status, not_found, revision_conflict};
use crate::harness::hibernation::{DispatchGate, DispatchPoll, OpenGate};
use crate::harness::pool::SessionKey;
use crate::harness::session_store::{
    DispatchAuthorization, DispatchBlock, DispatchCheck, TurnFence, check_dispatch,
    revalidate_dispatch, turn_fence,
};
use crate::scheduler;
use crate::state::{ActiveAttempt, AgentMeta, DaemonState, MissionMeta, agent_state, ref_id};
use crate::storage::{Accepted, Decision, Tx};

pub mod control;
pub mod rotation;
pub mod watchers;
pub mod waves;

pub const OUTBOX_KIND_STEER: &str = "steer_agent";
pub const OUTBOX_KIND_RESTART_AGENT: &str = "restart_agent";
pub const OUTBOX_KIND_SEND: &str = "send_agent";

/// Whether an outbox kind is runtime work the gated agent outbox worker dispatches.
pub fn is_agent_outbox_kind(kind: &str) -> bool {
    matches!(
        kind,
        OUTBOX_KIND_STEER | OUTBOX_KIND_RESTART_AGENT | OUTBOX_KIND_SEND
    )
}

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

pub fn send_intent_key(agent_id: &str, actor: &str, device_id: &str, command_id: &str) -> String {
    format_agent_intent_key("send", agent_id, actor, device_id, command_id)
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
    Send {
        agent_id: String,
        thread_id: String,
        turn_id: String,
        turn_generation: u64,
        payload_text: String,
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
    /// Starts the new turn `turn_id`; the agent is marked Running only once the runtime acknowledges.
    Send {
        payload_text: String,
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
    /// The `(turn_gen, pin_gen)` the intent was created for; `None` for intents written before it was recorded.
    pub origin: Option<TurnFence>,
    /// The claim transaction's gate authorization; set only on intents handed to the runner.
    pub authorization: Option<DispatchAuthorization>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DispatchError {
    #[error("transient dispatch failure: {0}")]
    Transient(String),
    #[error("permanent dispatch failure: {0}")]
    Permanent(String),
    /// Proven never started and owned by no runtime; settled at once as failed, never retried.
    #[error("dispatch not executed: {0}")]
    NotExecuted(String),
}

/// Runtime acknowledgment proving a provider runtime accepted and owns an outbox dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchAck {
    pub runtime_ack_id: String,
    /// The accepted attempt the outbox commit stores as `AgentMeta.active_attempt`.
    pub active: Option<ActiveAttempt>,
}

impl DispatchAck {
    pub fn new(runtime_ack_id: impl Into<String>) -> Self {
        Self {
            runtime_ack_id: runtime_ack_id.into(),
            active: None,
        }
    }
}

/// A rotation restart's seed and its retry count; `retry` is 0 on the first enqueue and 1 on the one allowed re-enqueue.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RestartRotation {
    pub rotation_gen: u64,
    pub target_session_gen: u64,
    /// Id of the seed `Artifact` the fresh session is seeded from.
    pub seed_ref: String,
    #[serde(default)]
    pub retry: u32,
}

/// The seed delivery recorded before the adapter is asked to deliver it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SeedDelivery {
    /// The reserved attempt; it carries the intent key and the session binding (key, `session_gen`, bind token).
    pub attempt: ActiveAttempt,
    /// The transcript ordinal the prepared seed covers, persisted before handoff; acceptance reconciliation passes it to `commit_turn_accepted` so accepted replay is never redelivered.
    pub delivered_through: i64,
}

/// The stable acknowledgment stamped with `commit_turn_accepted` under the same claim generation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SeedAck {
    pub runtime_ack_id: String,
    #[serde(default)]
    pub provider_turn_id: Option<String>,
    /// The claim generation that stamped it; a stale claim never overwrites a newer ack.
    pub claim_generation: u64,
}

/// `Retired` then `Seeding` means delivery may or may not have reached the provider; only `Seeded` proves acceptance.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RestartPhase {
    #[default]
    Planned,
    Retiring,
    Retired,
    Seeding(SeedDelivery),
    Seeded(SeedAck),
    /// The durable terminal decision (permanent rejection or the seed cap): reopen settles it, never re-dispatches.
    Failed(String),
}

/// Where a restart intent got to, persisted so a reopen resumes it instead of repeating it.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RestartProgress {
    #[serde(default)]
    pub phase: RestartPhase,
    #[serde(default)]
    pub seed_attempts: u32,
}

/// The restart payload's fields stored beside the tagged `AgentOutboxPayload`; rows without them decode to `None`.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RestartEnvelopes {
    #[serde(default)]
    pub rotation: Option<RestartRotation>,
    #[serde(default)]
    pub origin: Option<TurnFence>,
    #[serde(default)]
    pub progress: Option<RestartProgress>,
    /// T10 retry index stamped by the re-enqueue; 0 on the first enqueue.
    #[serde(default)]
    pub retry: u32,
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

    /// Called once the outbox committed `intent_key` as dispatched (a Send's turn has started).
    fn dispatched<'a>(&'a self, _intent_key: &'a str) -> Io<'a, ()> {
        Box::pin(async {})
    }

    /// Queries the runtime by stable `intent_key` before re-dispatching an interrupted claim.
    fn reconcile(&self, _intent_key: &str) -> Io<'_, Result<ReconcileOutcome, DispatchError>> {
        Box::pin(async {
            Ok(ReconcileOutcome::Uncertain(
                "reconciliation unsupported".into(),
            ))
        })
    }
}

/// Outbox worker retry backoff: doubles from `initial` up to `max` while intents stay retryable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxRetry {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for OutboxRetry {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(50),
            max: Duration::from_secs(5),
        }
    }
}

impl OutboxRetry {
    fn next(self, prev: Option<Duration>) -> Duration {
        prev.map(|prev| prev.saturating_mul(2).min(self.max))
            .unwrap_or(self.initial)
    }
}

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
    /// Restarts proven not executed that finished with their one T10 retry enqueued, not failed.
    pub retried: usize,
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

pub(crate) fn set_agent_state(
    tx: &mut Tx,
    agent_id: &str,
    state: AgentState,
) -> Result<Option<u64>, crate::error::Rejection> {
    let Some(mut agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return Ok(None);
    };
    if agent_state(&agent) == Some(state) && agent.overlay.is_none() {
        return Ok(Some(revision(&agent.r#ref)));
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
    if matches!(
        state,
        AgentState::Done | AgentState::Failed | AgentState::Stopped
    ) {
        waves::on_member_terminal(tx, agent_id)?;
    }
    Ok(Some(rev))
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
    let runtime_mode: v1::RuntimeMode = enum_field("runtime_mode", request.runtime_mode)?;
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
            runtime_mode: Some(runtime_mode as i32),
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
    if busy || backlog || unsettled_send(tx, &agent_id)? {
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
        (full_text.clone(), None)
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
    let turn_generation = tx
        .internal_ref()
        .agents
        .get(&agent_id)
        .map(|meta| meta.turn_generation + 1)
        .unwrap_or(1);
    let command_id = tx
        .request_id
        .map(str::to_owned)
        .unwrap_or_else(|| tx.next_id("send"));
    let actor = tx.actor.to_owned();
    let device_id = (!tx.device.is_empty())
        .then(|| tx.device.to_owned())
        .or_else(|| request.meta.as_ref().map(|m| m.device_id.clone()))
        .unwrap_or_default();
    let payload = AgentOutboxPayload::Send {
        agent_id: agent_id.clone(),
        thread_id: agent.thread_id,
        turn_id,
        turn_generation,
        payload_text: full_text,
        command_id: command_id.clone(),
        actor: actor.clone(),
        device_id: device_id.clone(),
        target_bytes: request
            .meta
            .as_ref()
            .and_then(|m| m.target.as_ref())
            .map(Message::encode_to_vec)
            .unwrap_or_default(),
        result_ref_bytes: result
            .as_ref()
            .map(Message::encode_to_vec)
            .unwrap_or_default(),
        revision: turn_generation,
    };
    let payload_bytes = encode_intent(tx, &agent_id, &payload)?;
    tx.enqueue(
        send_intent_key(&agent_id, &actor, &device_id, &command_id),
        OUTBOX_KIND_SEND,
        ("agents", &agent_id),
        payload_bytes,
    );
    Ok(Accepted::intent(turn_generation, result))
}

/// A Send whose turn the runtime has not yet acknowledged; a second Send would start a competing turn.
fn unsettled_send(tx: &Tx, agent_id: &str) -> Result<bool, crate::error::Rejection> {
    tx.sql
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox WHERE kind = ?1 AND target_kind = 'agents' AND target_id = ?2 AND state != 'done')",
            params![OUTBOX_KIND_SEND, agent_id],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
        .map_err(|_| issue(IssueCode::Unsupported))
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
    let payload_bytes = encode_intent(tx, &agent_id, &payload)?;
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
    // MCP retries send 0 for a stable digest: it skips only the CAS, never the resolved check above.
    if meta(&request.meta)?.expected_revision != 0 {
        expect_revision(&request.meta, revision(&owner_request.r#ref))?;
    }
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
    let was_ask_parent = matches!(
        owner_request.body,
        Some(v1::owner_request::Body::Escalation(_))
    );
    tx.put(owner_request);
    let still_blocked = tx
        .rows::<v1::OwnerRequest>()
        .values()
        .any(|other| other.source_id == source && other.blocking && other.resolution.is_none());
    if !still_blocked
        && tx.get::<v1::Agent>(&source).is_some_and(|agent| {
            match agent_state(agent) {
                Some(AgentState::NeedsYou) => true,
                // `ask_parent` parks the asker in Waiting until its parent answers.
                Some(AgentState::Waiting) => was_ask_parent,
                _ => false,
            }
        })
    {
        set_agent_state(tx, &source, AgentState::Running)?;
        let summary = match request.answer.as_ref().and_then(|a| a.answer.as_ref()) {
            Some(v1::request_answer::Answer::OptionKey(key)) => format!("option {key}"),
            Some(v1::request_answer::Answer::CustomRef(r)) => format!("{} {}", r.kind, r.id),
            Some(v1::request_answer::Answer::Approval(raw)) => format!("approval decision {raw}"),
            None => "no answer".to_owned(),
        };
        // The inbox holds the continuation through a pause; resume schedules it.
        waves::enqueue_system_wake(
            tx,
            &source,
            &format!("request_answer:{}", request.request_id),
            format!(
                "Your request {} was answered: {summary}.",
                request.request_id
            ),
            None,
        )?;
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
    crate::mcp::auth::revoke_agent_tokens_in_tx(tx, agent_id)?;
    let live = !matches!(
        agent_state(&agent),
        Some(AgentState::Done | AgentState::Failed | AgentState::Stopped)
    );
    // Marked before its Sends close, so neither their retirement nor the terminal hook sees a deliverable agent.
    if live && let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.explicit_stop = true;
    }
    close_unsettled_sends(tx, agent_id, "stop")?;
    if !live {
        return Ok(false);
    }
    set_agent_state(tx, agent_id, AgentState::Stopped)?;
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
    let rev = set_agent_state(tx, &agent_id, AgentState::Running)?.unwrap_or_default();
    scheduler::continue_turn(tx, &agent_id);
    if let Some(meta) = tx.internal().agents.get_mut(&agent_id) {
        meta.explicit_stop = false;
        meta.recovery_paused = false;
    }
    waves::on_parent_resumed(tx, &agent_id)?;
    refresh_mission(tx, &mission_id);
    Ok(Accepted::intent(rev, agent.r#ref))
}

pub(crate) fn restart_agent(tx: &mut Tx, request: &v1::RestartAgentRequest) -> Decision {
    let agent_id = agent_target(&request.meta)?;
    // Unknown agent wins over a bad policy, as before the restart_in_tx split.
    tx.get::<v1::Agent>(&agent_id).ok_or_else(not_found)?;
    let policy: v1::ContextPolicy = enum_field("context_policy", request.context_policy)?;
    restart_in_tx(tx, agent_id, policy, None, request.meta.as_ref())
}

pub(crate) fn restart_in_tx(
    tx: &mut Tx,
    agent_id: String,
    policy: v1::ContextPolicy,
    rotation: Option<RestartRotation>,
    meta: Option<&v1::CommandMeta>,
) -> Decision {
    let agent = tx
        .get::<v1::Agent>(&agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let mission_id = mission_of_agent(tx.state(), &agent_id).unwrap_or_default();
    if tx
        .get::<v1::Mission>(&mission_id)
        .is_some_and(|mission| pause_phase(mission) != v1::PausePhase::Live)
    {
        return Err(issue(IssueCode::GateBlocked));
    }
    close_unsettled_sends(tx, &agent_id, "restart")?;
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
    let rev = set_agent_state(tx, &agent_id, AgentState::Running)?.unwrap_or_default();
    if !mission_id.is_empty() {
        refresh_mission(tx, &mission_id);
    }
    let result = tx.get::<v1::Agent>(&agent_id).and_then(|a| a.r#ref.clone());
    let command_id = tx
        .request_id
        .map(str::to_owned)
        .unwrap_or_else(|| tx.next_id("restart"));
    let target_bytes = meta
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
        .or_else(|| meta.map(|m| m.device_id.clone()))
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
    let mut payload_bytes = encode_intent(tx, &agent_id, &payload)?;
    if let Some(rotation) = &rotation {
        payload_bytes = with_envelope(&payload_bytes, ENVELOPE_ROTATION, rotation)?;
    }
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
                 WHERE kind IN (?1, ?2, ?3) AND state = 'claimed'
                 ORDER BY created_cursor ASC, intent_key ASC",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        let mapped = stmt
            .query_map(
                params![
                    OUTBOX_KIND_STEER,
                    OUTBOX_KIND_RESTART_AGENT,
                    OUTBOX_KIND_SEND
                ],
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
    let mut intent = decode_outbox_payload(intent_key, claim_generation, payload_bytes)?;
    intent.dispatch.origin = envelope::<TurnFence>(payload_bytes, ENVELOPE_ORIGIN);
    Ok(intent)
}

const ENVELOPE_ORIGIN: &str = "origin";
const ENVELOPE_CLAIM: &str = "claim";
const ENVELOPE_ROTATION: &str = "rotation";
const ENVELOPE_RETRY: &str = "retry";
pub(crate) const ENVELOPE_PROGRESS: &str = "progress";

/// The claim's authorization persisted beside the payload, so quiescence can see which session it holds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ClaimRecord {
    /// `(harness_key, provider_key, account_key)` of the authorized session; `None` when the agent had none.
    session: Option<(String, String, String)>,
    session_gen: i64,
}

/// Reads an envelope field stored beside the tagged payload; serde ignores it when decoding the payload.
pub(crate) fn envelope<T: serde::de::DeserializeOwned>(payload: &[u8], field: &str) -> Option<T> {
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    serde_json::from_value(value.get(field)?.clone()).ok()
}

pub(crate) fn with_envelope<T: serde::Serialize>(
    payload: &[u8],
    field: &str,
    entry: &T,
) -> Result<Vec<u8>, crate::error::Rejection> {
    let mut value: serde_json::Value =
        serde_json::from_slice(payload).map_err(|_| issue(IssueCode::Unsupported))?;
    let entry = serde_json::to_value(entry).map_err(|_| issue(IssueCode::Unsupported))?;
    value
        .as_object_mut()
        .ok_or_else(|| issue(IssueCode::Unsupported))?
        .insert(field.to_owned(), entry);
    serde_json::to_vec(&value).map_err(|_| issue(IssueCode::Unsupported))
}

/// Serializes a new intent stamped with the agent's live turn and pin generations as its origin.
fn encode_intent(
    tx: &Tx,
    agent_id: &str,
    payload: &AgentOutboxPayload,
) -> Result<Vec<u8>, crate::error::Rejection> {
    let bytes = serde_json::to_vec(payload).map_err(|_| issue(IssueCode::Unsupported))?;
    with_envelope(&bytes, ENVELOPE_ORIGIN, &turn_fence(tx, agent_id))
}

/// The session each claimed runtime intent of `agent_id` was authorized against; `None` entries hold no session.
pub(crate) fn claimed_dispatch_keys(
    sql: &rusqlite::Connection,
    agent_id: &str,
) -> rusqlite::Result<Vec<Option<SessionKey>>> {
    let mut stmt = sql.prepare(
        "SELECT payload FROM outbox
         WHERE kind IN (?1, ?2, ?3) AND state = 'claimed' AND target_kind = 'agents' AND target_id = ?4",
    )?;
    let payloads = stmt
        .query_map(
            params![
                OUTBOX_KIND_STEER,
                OUTBOX_KIND_RESTART_AGENT,
                OUTBOX_KIND_SEND,
                agent_id
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(payloads
        .iter()
        .map(|payload| {
            envelope::<ClaimRecord>(payload, ENVELOPE_CLAIM)
                .and_then(|claim| claim.session)
                .map(|(harness_key, provider_key, account_key)| SessionKey {
                    agent_id: agent_id.to_owned(),
                    harness_key,
                    provider_key,
                    account_key,
                })
        })
        .collect())
}

fn decode_outbox_payload(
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
                    origin: None,
                    authorization: None,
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
        AgentOutboxPayload::Send {
            agent_id,
            thread_id,
            turn_id,
            turn_generation,
            payload_text,
            command_id,
            actor,
            device_id,
            target_bytes,
            result_ref_bytes,
            revision,
        } => Ok(ClaimedAgentIntent {
            dispatch: AgentDispatch {
                intent_key,
                claim_generation,
                agent_id,
                thread_id,
                turn_id,
                turn_generation,
                command_id,
                origin: None,
                authorization: None,
                action: AgentDispatchAction::Send { payload_text },
            },
            actor,
            device_id,
            target: decode_target(&target_bytes),
            result_ref: decode_ref(&result_ref_bytes),
            revision,
        }),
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
                    origin: None,
                    authorization: None,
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

/// `(intent_key, agent_id)` of every pending runtime intent, oldest first.
fn pending_agent_outbox(tx: &mut Tx) -> Result<Vec<(String, String)>, crate::error::Rejection> {
    let rows: Vec<(String, Vec<u8>, i64)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT intent_key, payload, claim_generation FROM outbox
                 WHERE kind IN (?1, ?2, ?3) AND state = 'pending'
                 ORDER BY created_cursor ASC, intent_key ASC",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        let mapped = stmt
            .query_map(
                params![
                    OUTBOX_KIND_STEER,
                    OUTBOX_KIND_RESTART_AGENT,
                    OUTBOX_KIND_SEND
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        mapped
            .collect::<Result<_, _>>()
            .map_err(|_| issue(IssueCode::Unsupported))?
    };
    rows.into_iter()
        .map(|(intent_key, payload, generation)| {
            let agent_id =
                decode_claimed_intent(intent_key.clone(), generation.max(0) as u64, &payload)?
                    .dispatch
                    .agent_id;
            Ok((intent_key, agent_id))
        })
        .collect()
}

enum IntentClaim {
    Claimed(Box<ClaimedAgentIntent>, DispatchAuthorization),
    Cold,
    Blocked(DispatchBlock),
    /// Created for a turn or pin that has since moved: settled failed, never re-authorized.
    Stale,
    /// Another drain claimed or settled it first.
    Gone,
}

/// Claims one pending intent only if `check_dispatch` authorizes its agent in this same transaction.
fn claim_intent(
    tx: &mut Tx,
    intent_key: &str,
    admission_open: bool,
) -> Result<IntentClaim, crate::error::Rejection> {
    let row: Option<(Vec<u8>, i64)> = tx
        .sql
        .query_row(
            "SELECT payload, claim_generation FROM outbox WHERE intent_key = ?1 AND state = 'pending'",
            params![intent_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let Some((payload, generation)) = row else {
        return Ok(IntentClaim::Gone);
    };
    let next_gen = (generation.max(0) as u64) + 1;
    let mut intent = decode_claimed_intent(intent_key.to_owned(), next_gen, &payload)?;
    if !admission_open {
        return Ok(IntentClaim::Blocked(DispatchBlock::ShuttingDown));
    }
    let restart = matches!(
        intent.dispatch.action,
        AgentDispatchAction::RestartAgent { .. }
    );
    let auth = match check_dispatch(tx, &intent.dispatch.agent_id) {
        DispatchCheck::Authorized(auth) => auth,
        // W0-F1: waking a cold source would resume its old context natively; the restart plan retires it instead.
        DispatchCheck::Cold(key) if restart => {
            let Some(handle) = crate::harness::session_store::load(tx.sql, &key)
                .map_err(|_| issue(IssueCode::Unsupported))?
            else {
                return Ok(IntentClaim::Blocked(DispatchBlock::FenceMoved));
            };
            let turn = turn_fence(tx, &intent.dispatch.agent_id);
            DispatchAuthorization {
                agent_id: intent.dispatch.agent_id.clone(),
                key: Some(key),
                turn_gen: turn.turn_gen,
                pin_gen: turn.pin_gen,
                session_gen: handle.session_gen,
            }
        }
        DispatchCheck::Cold(_) => return Ok(IntentClaim::Cold),
        DispatchCheck::Blocked(block) => return Ok(IntentClaim::Blocked(block)),
    };
    let record = ClaimRecord {
        session: auth.key.as_ref().map(|key| {
            (
                key.harness_key.clone(),
                key.provider_key.clone(),
                key.account_key.clone(),
            )
        }),
        session_gen: auth.session_gen,
    };
    let stamped = with_envelope(&payload, ENVELOPE_CLAIM, &record)?;
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'claimed', claim_generation = ?2, payload = ?3
             WHERE intent_key = ?1 AND state = 'pending'",
            params![intent_key, next_gen as i64, stamped],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let created_for = intent.dispatch.origin;
    if created_for
        .is_some_and(|origin| origin.turn_gen != auth.turn_gen || origin.pin_gen != auth.pin_gen)
    {
        fail_claim(
            tx,
            intent.settlement(),
            issue(IssueCode::StaleTurn).into_issue(),
        )?;
        return Ok(IntentClaim::Stale);
    }
    intent.dispatch.authorization = Some(auth.clone());
    Ok(IntentClaim::Claimed(Box::new(intent), auth))
}

/// The dispatch-time revalidation tx: a still-authorized Send takes the system inbox as it stands now.
/// `Ok(None)` retires a wake Send with nothing left to deliver.
fn revalidate_for_dispatch(
    tx: &mut Tx,
    mut item: Box<ClaimedAgentIntent>,
    auth: &DispatchAuthorization,
) -> Result<Result<Option<Box<ClaimedAgentIntent>>, DispatchBlock>, crate::error::Rejection> {
    let (intent_key, claim_generation) = (
        item.dispatch.intent_key.clone(),
        item.dispatch.claim_generation,
    );
    if matches!(
        item.dispatch.action,
        AgentDispatchAction::RestartAgent { .. }
    ) {
        // The restart's plan tx re-checks every fence against its durable progress; a cold source is expected here.
        return Ok(match claim_held(tx, &intent_key, claim_generation)? {
            true => Ok(Some(item)),
            false => Err(DispatchBlock::FenceMoved),
        });
    }
    if let Err(block) = revalidate_claim(tx, &intent_key, claim_generation, auth)? {
        return Ok(Err(block));
    }
    if let AgentDispatchAction::Send { payload_text } = &mut item.dispatch.action
        && !waves::copy_into_send(tx, &intent_key, &item.dispatch.agent_id, payload_text)?
    {
        finish_claim(tx, &intent_key, claim_generation, "done")?;
        return Ok(Ok(None));
    }
    Ok(Ok(Some(item)))
}

/// Fails a pending intent whose session's resume the runtime permanently refused at this turn; never retried.
fn refuse_intent(
    tx: &mut Tx,
    intent_key: &str,
    reason: String,
) -> Result<bool, crate::error::Rejection> {
    let row: Option<(Vec<u8>, i64)> = tx
        .sql
        .query_row(
            "SELECT payload, claim_generation FROM outbox WHERE intent_key = ?1 AND state = 'pending'",
            params![intent_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let Some((payload, generation)) = row else {
        return Ok(false);
    };
    let next_gen = (generation.max(0) as u64) + 1;
    let intent = decode_claimed_intent(intent_key.to_owned(), next_gen, &payload)?;
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'claimed', claim_generation = ?2
             WHERE intent_key = ?1 AND state = 'pending'",
            params![intent_key, next_gen as i64],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    fail_dispatched(tx, intent.settlement(), format!("resume refused: {reason}"))
}

/// Re-checks a claim's authorization right before runtime dispatch; a moved fence requeues it undispatched.
fn revalidate_claim(
    tx: &mut Tx,
    intent_key: &str,
    claim_generation: u64,
    auth: &DispatchAuthorization,
) -> Result<Result<(), DispatchBlock>, crate::error::Rejection> {
    if !claim_held(tx, intent_key, claim_generation)? {
        return Ok(Err(DispatchBlock::FenceMoved));
    }
    let checked = revalidate_dispatch(tx, auth);
    if checked.is_err() {
        requeue_claim(tx, intent_key, claim_generation)?;
    }
    Ok(checked)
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

/// Settlement data copied off a claimed intent before its dispatch moves into the runner.
struct ClaimSettlement {
    intent_key: String,
    agent_id: String,
    claim_generation: u64,
    command_id: String,
    promoted_item_id: Option<String>,
    started_turn: Option<(String, String)>,
    /// A restart's own turn `(agent_id, turn_id, turn_generation)`, settled when the restart fails terminally.
    restart_turn: Option<(String, String, u64)>,
    origin: Option<TurnFence>,
    actor: String,
    device_id: String,
    target: Option<v1::Target>,
    result_ref: Option<v1::Ref>,
    revision: u64,
}

impl ClaimedAgentIntent {
    fn settlement(&self) -> ClaimSettlement {
        let dispatch = &self.dispatch;
        let (promoted_item_id, started_turn) = match &dispatch.action {
            AgentDispatchAction::Steer {
                promoted_item_id, ..
            } => (promoted_item_id.clone(), None),
            AgentDispatchAction::RestartAgent { .. } => (None, None),
            AgentDispatchAction::Send { .. } => (
                None,
                Some((dispatch.agent_id.clone(), dispatch.turn_id.clone())),
            ),
        };
        let restart_turn = matches!(dispatch.action, AgentDispatchAction::RestartAgent { .. })
            .then(|| {
                (
                    dispatch.agent_id.clone(),
                    dispatch.turn_id.clone(),
                    dispatch.turn_generation,
                )
            });
        ClaimSettlement {
            intent_key: dispatch.intent_key.clone(),
            agent_id: dispatch.agent_id.clone(),
            claim_generation: dispatch.claim_generation,
            command_id: dispatch.command_id.clone(),
            promoted_item_id,
            started_turn,
            restart_turn,
            origin: dispatch.origin,
            actor: self.actor.clone(),
            device_id: self.device_id.clone(),
            target: self.target.clone(),
            result_ref: self.result_ref.clone(),
            revision: self.revision,
        }
    }
}

/// CAS `claimed → state` on the exact claim generation; false when the claim already moved.
fn finish_claim(
    tx: &mut Tx,
    intent_key: &str,
    claim_generation: u64,
    state: &str,
) -> Result<bool, crate::error::Rejection> {
    let updated = tx
        .sql
        .execute(
            "UPDATE outbox SET state = ?3
             WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
            params![intent_key, claim_generation as i64, state],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(updated == 1)
}

/// True while `intent_key` is still claimed at exactly `claim_generation`.
fn claim_held(
    tx: &Tx,
    intent_key: &str,
    claim_generation: u64,
) -> Result<bool, crate::error::Rejection> {
    Ok(claim_state(tx, intent_key, claim_generation)?.as_deref() == Some("claimed"))
}

/// The outbox state of `intent_key` while its row is still at exactly `claim_generation`.
fn claim_state(
    tx: &Tx,
    intent_key: &str,
    claim_generation: u64,
) -> Result<Option<String>, crate::error::Rejection> {
    tx.sql
        .query_row(
            "SELECT state FROM outbox WHERE intent_key = ?1 AND claim_generation = ?2",
            params![intent_key, claim_generation as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))
}

/// A restart that left the runner `Transient`: a seed that may have reached a provider stays claimed for
/// reconcile; otherwise it is requeued with its durable progress, and the restart plan (never a cold wake) resumes it.
fn restart_transient(
    tx: &mut Tx,
    intent_key: &str,
    claim_generation: u64,
) -> Result<bool, crate::error::Rejection> {
    let row = crate::harness::session_store::restart_row(tx, intent_key)
        .map_err(|_| issue(IssueCode::Unsupported))?;
    if row.is_some_and(|row| crate::harness::restart::seed_in_flight(&row.envelopes)) {
        return Ok(false);
    }
    requeue_claim(tx, intent_key, claim_generation)
}

/// How `fail_restart` finished a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartEnd {
    /// The claim had already moved; nothing changed.
    Moved,
    /// Finished with its one T10 retry enqueued.
    Retried,
    /// Failed terminally, its turn settled (OD2).
    Failed,
}

impl RestartEnd {
    fn count(self, report: &mut AgentOutboxReport) {
        match self {
            RestartEnd::Moved => {}
            RestartEnd::Retried => report.retried += 1,
            RestartEnd::Failed => report.failed += 1,
        }
    }
}

/// A restart that cannot or did not execute. T10: the first proven non-execution finishes this row and enqueues
/// one `:r1` retry in the same tx; a retry, a Stop or an exhausted cap fails it, abandons its rotation and (OD2)
/// settles its turn, since nothing of it runs.
fn fail_restart(
    tx: &mut Tx,
    s: ClaimSettlement,
    reason: String,
    retryable: bool,
) -> Result<RestartEnd, crate::error::Rejection> {
    let finished = |done: bool| match done {
        true => RestartEnd::Failed,
        false => RestartEnd::Moved,
    };
    let Some((agent_id, turn_id, turn_generation)) = s.restart_turn.clone() else {
        return fail_dispatched(tx, s, reason).map(finished);
    };
    let envelopes = crate::harness::session_store::restart_row(tx, &s.intent_key)
        .map_err(|_| issue(IssueCode::Unsupported))?
        .map(|row| row.envelopes)
        .unwrap_or_default();
    let stopped = crate::harness::session_store::resume_fence(tx, &agent_id)
        == Some(crate::harness::session_store::ResumeFence::Stopped);
    if retryable
        && !stopped
        && crate::harness::restart::retry_index(&envelopes) == 0
        && let Some(retried) = retry_restart(tx, &s, &agent_id, &envelopes)?
    {
        return Ok(match retried {
            true => RestartEnd::Retried,
            false => RestartEnd::Moved,
        });
    }
    if let Some(rotation) = &envelopes.rotation {
        rotation::abandon_in_tx(tx, &agent_id, rotation.rotation_gen);
    }
    crate::harness::restart::release_attempt_in_tx(tx, &agent_id, &s.intent_key);
    if !fail_dispatched(tx, s, reason)? {
        return Ok(RestartEnd::Moved);
    }
    let pin_generation = tx
        .get::<v1::Pin>(&agent_id)
        .map(|pin| pin.generation)
        .unwrap_or_default();
    match settle_turn(tx, &agent_id, &turn_id, turn_generation, pin_generation) {
        Ok(_) => Ok(RestartEnd::Failed),
        Err(rejection)
            if [IssueCode::StaleTurn, IssueCode::OwnershipUncertain]
                .iter()
                .any(|code| rejection.issue().code == Some(*code as i32)) =>
        {
            Ok(RestartEnd::Failed)
        }
        Err(rejection) => Err(rejection),
    }
}

/// T10's one retry: done here plus `<key>:r1` carrying the origin and progress; `None` when the rotation it
/// would retry is no longer the applied one.
fn retry_restart(
    tx: &mut Tx,
    s: &ClaimSettlement,
    agent_id: &str,
    envelopes: &RestartEnvelopes,
) -> Result<Option<bool>, crate::error::Rejection> {
    let rotation = match &envelopes.rotation {
        None => None,
        Some(sent) => {
            let applied = tx
                .internal_ref()
                .agents
                .get(agent_id)
                .and_then(|meta| meta.rotation.as_ref())
                .filter(|intent| {
                    intent.rotation_gen == sent.rotation_gen
                        && intent.state == crate::state::RotationState::Applied
                })
                .and_then(|intent| rotation::restart_rotation(intent, 1));
            match applied {
                Some(retried) => Some(retried),
                None => return Ok(None),
            }
        }
    };
    let payload: Option<Vec<u8>> = tx
        .sql
        .query_row(
            "SELECT payload FROM outbox WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
            params![s.intent_key, s.claim_generation as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let Some(payload) = payload else {
        return Ok(Some(false));
    };
    let mut value: serde_json::Value =
        serde_json::from_slice(&payload).map_err(|_| issue(IssueCode::Unsupported))?;
    if let Some(object) = value.as_object_mut() {
        object.remove(ENVELOPE_CLAIM);
    }
    let mut bytes = serde_json::to_vec(&value).map_err(|_| issue(IssueCode::Unsupported))?;
    if let Some(rotation) = &rotation {
        bytes = with_envelope(&bytes, ENVELOPE_ROTATION, rotation)?;
    }
    let retry = crate::harness::restart::retry_index(envelopes) + 1;
    bytes = with_envelope(&bytes, ENVELOPE_RETRY, &retry)?;
    if !finish_claim(tx, &s.intent_key, s.claim_generation, "done")? {
        return Ok(Some(false));
    }
    tx.enqueue(
        crate::harness::restart::retry_key(&s.intent_key),
        OUTBOX_KIND_RESTART_AGENT,
        ("agents", agent_id),
        bytes,
    );
    Ok(Some(true))
}

/// Returns an undispatched claim to `pending` so a later drain retries it.
fn requeue_claim(
    tx: &mut Tx,
    intent_key: &str,
    claim_generation: u64,
) -> Result<bool, crate::error::Rejection> {
    finish_claim(tx, intent_key, claim_generation, "pending")
}

/// How `settle_dispatched` left an acknowledged claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dispatched {
    /// This call settled the claim, done or closed as stale.
    Settled,
    /// A Send already closed at this claim (Stop/Restart) while in flight: only its acceptance is recorded.
    Closed,
    /// The claim moved to another generation; nothing of this dispatch is recorded.
    Moved,
}

/// The runtime owns the intent: its acceptance lands on the reservation, then mark it done, consume its promoted
/// item, start a Send's turn, complete the receipt. A Send closed at this exact claim still records acceptance.
fn settle_dispatched(
    tx: &mut Tx,
    s: ClaimSettlement,
    accepted: Option<ActiveAttempt>,
) -> Result<Dispatched, crate::error::Rejection> {
    let closed = match claim_state(tx, &s.intent_key, s.claim_generation)?.as_deref() {
        Some("claimed") => false,
        Some("done") if s.started_turn.is_some() => true,
        _ => return Ok(Dispatched::Moved),
    };
    if let Some(accepted) = accepted.filter(|accepted| accepted.intent_key == s.intent_key) {
        crate::harness::settle::accept_attempt_in_tx(tx, &s.agent_id, &accepted);
    }
    if closed {
        return Ok(Dispatched::Closed);
    }
    if let Some((agent_id, _)) = &s.started_turn
        && s.origin
            .is_some_and(|origin| origin != turn_fence(tx, agent_id))
    {
        close_send(tx, &s.intent_key, true, "stale")?;
        return Ok(Dispatched::Settled);
    }
    if !finish_claim(tx, &s.intent_key, s.claim_generation, "done")? {
        return Ok(Dispatched::Moved);
    }
    if let Some(qid) = s.promoted_item_id
        && tx
            .get::<v1::QueueItem>(&qid)
            .is_some_and(|q| q.claim_id.as_deref() == Some(s.command_id.as_str()))
    {
        tx.remove::<v1::QueueItem>(&qid);
    }
    if let Some((agent_id, turn_id)) = s.started_turn {
        waves::on_send_started(tx, &agent_id, &s.intent_key, &turn_id)?;
        start_turn(tx, &agent_id, turn_id)?;
    }
    settle_outbox_receipt(
        tx,
        s.actor,
        s.device_id,
        v1::Receipt {
            client_request_id: s.command_id,
            target: s.target,
            phase: Some(v1::ReceiptPhase::Completed as i32),
            revision: s.revision,
            result: s.result_ref,
            ..Default::default()
        },
    )?;
    Ok(Dispatched::Settled)
}

/// Runtime rejection or proven non-execution: fails the claim with a provider issue carrying `reason`.
fn fail_dispatched(
    tx: &mut Tx,
    s: ClaimSettlement,
    reason: String,
) -> Result<bool, crate::error::Rejection> {
    let failure = v1::Issue {
        provider: Some(v1::ProviderError {
            reason_code: reason,
            ..Default::default()
        }),
        ..issue(IssueCode::ProviderFailure).into_issue()
    };
    fail_claim(tx, s, failure)
}

/// Marks a claim done without running it: restores a promoted item's rank and fails the receipt with `failure`.
fn fail_claim(
    tx: &mut Tx,
    s: ClaimSettlement,
    failure: v1::Issue,
) -> Result<bool, crate::error::Rejection> {
    if !finish_claim(tx, &s.intent_key, s.claim_generation, "done")? {
        return Ok(false);
    }
    if let Some(qid) = s.promoted_item_id
        && let Some(mut q) = tx.get::<v1::QueueItem>(&qid).cloned()
        && q.claim_id.as_deref() == Some(s.command_id.as_str())
    {
        let next_rev = revision(&q.r#ref) + 1;
        q.r#ref = Some(tx.make_ref("queue", &qid, next_rev));
        q.claim_id = None;
        tx.put(q);
    }
    settle_outbox_receipt(
        tx,
        s.actor,
        s.device_id,
        v1::Receipt {
            client_request_id: s.command_id,
            target: s.target,
            phase: Some(v1::ReceiptPhase::Failed as i32),
            revision: 0,
            result: None,
            issue: Some(failure),
            ..Default::default()
        },
    )?;
    Ok(true)
}

/// Fences a still-claimed intent whose runtime outcome is unknowable; never blindly retried.
fn fence_uncertain(
    tx: &mut Tx,
    intent_key: String,
    claim_generation: u64,
    reason: String,
) -> Result<bool, crate::error::Rejection> {
    let still_claimed = claim_held(tx, &intent_key, claim_generation)?;
    if still_claimed {
        tx.internal()
            .uncertain_outbox_intents
            .insert(intent_key, reason);
    }
    Ok(still_claimed)
}

/// An unknowable runtime outcome: a Send closes as `unknown` (never re-dispatched), other intents stay fenced.
fn unknown_outcome(
    tx: &mut Tx,
    s: ClaimSettlement,
    reason: String,
) -> Result<bool, crate::error::Rejection> {
    match s.started_turn {
        Some(_) => close_send(tx, &s.intent_key, true, "reconcile"),
        None => fence_uncertain(tx, s.intent_key, s.claim_generation, reason),
    }
}

/// Closes Sends fenced as uncertain by earlier reconciliation, so none blocks the agent's next Send.
fn close_fenced_sends(tx: &mut Tx) -> Result<(), crate::error::Rejection> {
    let fenced: Vec<String> = tx
        .internal_ref()
        .uncertain_outbox_intents
        .keys()
        .cloned()
        .collect();
    for intent_key in fenced {
        let is_claimed_send: bool = tx
            .sql
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE intent_key = ?1 AND kind = ?2 AND state = 'claimed')",
                params![intent_key, OUTBOX_KIND_SEND],
                |row| row.get::<_, i64>(0).map(|v| v != 0),
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        if is_claimed_send {
            close_send(tx, &intent_key, true, "reconcile")?;
        }
    }
    Ok(())
}

/// Closes every unsettled Send of `agent_id` in the caller's tx: unclaimed ones are voided, claimed ones end `unknown`.
fn close_unsettled_sends(
    tx: &mut Tx,
    agent_id: &str,
    cause: &str,
) -> Result<(), crate::error::Rejection> {
    let rows: Vec<(String, String)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT intent_key, state FROM outbox
                 WHERE kind = ?1 AND target_kind = 'agents' AND target_id = ?2 AND state != 'done'
                 ORDER BY created_cursor ASC, intent_key ASC",
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        let mapped = stmt
            .query_map(params![OUTBOX_KIND_SEND, agent_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(|_| issue(IssueCode::Unsupported))?;
        mapped
            .collect::<Result<_, _>>()
            .map_err(|_| issue(IssueCode::Unsupported))?
    };
    for (intent_key, state) in rows {
        close_send(tx, &intent_key, state == "claimed", cause)?;
    }
    Ok(())
}

/// Marks one Send done without starting its turn, fails its receipt and leaves a transcript notice.
fn close_send(
    tx: &mut Tx,
    intent_key: &str,
    claimed: bool,
    cause: &str,
) -> Result<bool, crate::error::Rejection> {
    let payload: Option<Vec<u8>> = tx
        .sql
        .query_row(
            "SELECT payload FROM outbox WHERE intent_key = ?1 AND state != 'done'",
            params![intent_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    tx.sql
        .execute(
            "UPDATE outbox SET state = 'done' WHERE intent_key = ?1 AND state != 'done'",
            params![intent_key],
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    tx.internal().uncertain_outbox_intents.remove(intent_key);
    let s = decode_claimed_intent(intent_key.to_owned(), 0, &payload)?.settlement();
    let (code, label) = match claimed {
        true => (
            IssueCode::OwnershipUncertain,
            format!("send_outcome_unknown:{cause}"),
        ),
        false => (IssueCode::StaleTurn, format!("send_cancelled:{cause}")),
    };
    if let Some((agent_id, _)) = &s.started_turn
        && let Some(agent) = tx.get::<v1::Agent>(agent_id).cloned()
    {
        let ordinal = tx
            .rows::<v1::TranscriptItem>()
            .values()
            .filter(|item| item.thread_id == agent.thread_id)
            .map(|item| item.ordinal)
            .max()
            .unwrap_or(0)
            + 1;
        let turn_id = tx
            .internal_ref()
            .agents
            .get(agent_id)
            .map(|meta| meta.turn_id.clone())
            .unwrap_or_default();
        let (item_id, marker_id) = (tx.next_id("transcript"), tx.next_id("marker"));
        tx.put(v1::TranscriptItem {
            r#ref: Some(tx.make_ref("transcript", &item_id, 1)),
            thread_id: agent.thread_id,
            turn_id,
            wave_id: agent.wave_id.unwrap_or_default(),
            ordinal,
            occurred_at: Some(ts(tx.now)),
            body: Some(v1::transcript_item::Body::Marker(v1::MarkerNotice {
                marker_id,
                label,
            })),
        });
    }
    settle_outbox_receipt(
        tx,
        s.actor,
        s.device_id,
        v1::Receipt {
            client_request_id: s.command_id,
            target: s.target,
            phase: Some(v1::ReceiptPhase::Failed as i32),
            revision: 0,
            result: None,
            issue: Some(issue(code).into_issue()),
            ..Default::default()
        },
    )?;
    Ok(true)
}

/// Mirror of `start_turn`: ends the turn through `turn_boundary`, then returns an agent still Running it to Waiting.
pub(crate) fn settle_turn(
    tx: &mut Tx,
    agent_id: &str,
    turn_id: &str,
    turn_generation: u64,
    pin_generation: u64,
) -> Result<Option<v1::Pin>, crate::error::Rejection> {
    let next = scheduler::turn_boundary(tx, agent_id, turn_id, turn_generation, pin_generation)?;
    if tx
        .get::<v1::Agent>(agent_id)
        .is_some_and(|agent| agent_state(agent) == Some(AgentState::Running))
    {
        set_agent_state(tx, agent_id, AgentState::Waiting)?;
        if let Some(mission_id) = mission_of_agent(tx.state(), agent_id) {
            refresh_mission(tx, &mission_id);
        }
    }
    Ok(next)
}

/// A dispatched Send's turn begins: the agent's turn advances and it is marked Running.
fn start_turn(tx: &mut Tx, agent_id: &str, turn_id: String) -> Result<(), crate::error::Rejection> {
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.turn_id = turn_id;
        meta.turn_generation += 1;
        meta.turn_settled = false;
    }
    set_agent_state(tx, agent_id, AgentState::Running)?;
    if let Some(mission_id) = mission_of_agent(tx.state(), agent_id) {
        refresh_mission(tx, &mission_id);
    }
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
        self.drain_agent_outbox_gated(runner, Arc::new(OpenGate))
            .await
    }

    /// `drain_agent_outbox` that dispatches only agents `gate` reports `Ready`; blocked intents stay pending.
    pub async fn drain_agent_outbox_gated(
        &self,
        runner: &dyn AgentRunner,
        gate: Arc<dyn DispatchGate>,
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
        self.drain_agent_outbox_owned(runner, &gate).await
    }

    async fn drain_agent_outbox_owned(
        &self,
        runner: &dyn AgentRunner,
        gate: &Arc<dyn DispatchGate>,
    ) -> Result<AgentOutboxReport, Status> {
        let mut report = AgentOutboxReport::default();

        // Step 1: reconcile any previously claimed intents by stable intent_key before re-dispatching.
        self.settle(close_fenced_sends).await?;
        let existing_claimed = self
            .host(load_claimed_agent_outbox)
            .await?
            .map_err(issue_status)?;
        for item in existing_claimed {
            let settlement = item.settlement();
            let intent_key = settlement.intent_key.clone();
            let claim_generation = settlement.claim_generation;
            match runner.reconcile(&intent_key).await {
                Ok(ReconcileOutcome::Confirmed(ack)) if !ack.runtime_ack_id.trim().is_empty() => {
                    self.acknowledged(runner, settlement, ack.active, &mut report)
                        .await?;
                }
                Ok(ReconcileOutcome::NotExecuted) if settlement.restart_turn.is_some() => {
                    let reason = "restart proven not executed".to_owned();
                    self.end_restart(settlement, reason, true, &mut report)
                        .await?;
                }
                Ok(ReconcileOutcome::NotExecuted) => {
                    self.settle(move |tx| requeue_claim(tx, &intent_key, claim_generation))
                        .await?;
                }
                Ok(ReconcileOutcome::Confirmed(_)) => {
                    let reason = "reconciliation returned empty runtime acknowledgment".to_owned();
                    if self
                        .settle(move |tx| unknown_outcome(tx, settlement, reason))
                        .await?
                    {
                        report.uncertain += 1;
                    }
                }
                Ok(ReconcileOutcome::Uncertain(reason)) | Err(DispatchError::Permanent(reason)) => {
                    if self
                        .settle(move |tx| unknown_outcome(tx, settlement, reason))
                        .await?
                    {
                        report.uncertain += 1;
                    }
                }
                Err(DispatchError::NotExecuted(reason)) => {
                    self.end_restart(settlement, reason, false, &mut report)
                        .await?;
                }
                Err(DispatchError::Transient(_)) => {
                    report.retryable += 1;
                }
            }
        }

        // Step 2: claim each intent in its own check_dispatch transaction; cold agents resume off this path.
        let mut claimed = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for (intent_key, agent_id) in self.settle(pending_agent_outbox).await? {
            if skipped.contains(&agent_id) {
                report.retryable += 1;
                continue;
            }
            let admission_open = gate.admission_open();
            let claiming = intent_key.clone();
            let block = match self
                .settle(move |tx| claim_intent(tx, &claiming, admission_open))
                .await?
            {
                IntentClaim::Claimed(item, auth) => {
                    claimed.push((item, auth));
                    continue;
                }
                IntentClaim::Gone => continue,
                IntentClaim::Stale => {
                    report.failed += 1;
                    continue;
                }
                // Polling (not `resume_cold`) surfaces a parked permanent refusal; otherwise it starts the resume.
                IntentClaim::Cold => {
                    match Arc::clone(gate).poll_dispatchable(agent_id.clone()).await {
                        DispatchPoll::Blocked(block) => block,
                        DispatchPoll::Ready | DispatchPoll::Pending => DispatchBlock::FenceMoved,
                    }
                }
                IntentClaim::Blocked(block) => block,
            };
            match block {
                DispatchBlock::ResumeRefused { reason } => {
                    if self
                        .settle(move |tx| refuse_intent(tx, &intent_key, reason))
                        .await?
                    {
                        report.failed += 1;
                    }
                }
                block => {
                    tracing::debug!(%agent_id, ?block, "agent dispatch gated; intents stay pending");
                    skipped.push(agent_id);
                    report.retryable += 1;
                }
            }
        }
        report.claimed = claimed.len();
        for (item, auth) in claimed {
            let checked = self
                .settle(move |tx| revalidate_for_dispatch(tx, item, &auth))
                .await?;
            match checked {
                Ok(Some(item)) => self.dispatch_claimed(runner, *item, &mut report).await?,
                Ok(None) => {}
                Err(reason) => {
                    tracing::debug!(?reason, "dispatch fence moved after claim; intent requeued");
                    report.retryable += 1;
                }
            }
        }
        Ok(report)
    }

    /// Records a runtime acknowledgment; any dispatch the runtime now owns gets its terminal tracked.
    async fn acknowledged(
        &self,
        runner: &dyn AgentRunner,
        settlement: ClaimSettlement,
        active: Option<ActiveAttempt>,
        report: &mut AgentOutboxReport,
    ) -> Result<(), Status> {
        let intent_key = settlement.intent_key.clone();
        let dispatched = self
            .settle(move |tx| settle_dispatched(tx, settlement, active))
            .await?;
        if dispatched != Dispatched::Moved {
            runner.dispatched(&intent_key).await;
        }
        if dispatched == Dispatched::Settled {
            report.settled += 1;
        }
        Ok(())
    }

    /// Hands one claimed intent to the runner and settles, requeues or fails its claim by the outcome.
    async fn dispatch_claimed(
        &self,
        runner: &dyn AgentRunner,
        item: ClaimedAgentIntent,
        report: &mut AgentOutboxReport,
    ) -> Result<(), Status> {
        let settlement = item.settlement();
        let dispatch_result = match runner.dispatch(item.dispatch).await {
            Ok(ack) if !ack.runtime_ack_id.trim().is_empty() => Ok(ack),
            Ok(_) => Err(DispatchError::Permanent(
                "runner returned empty runtime acknowledgment".into(),
            )),
            Err(error) => Err(error),
        };
        match dispatch_result {
            Ok(ack) => {
                self.acknowledged(runner, settlement, ack.active, report)
                    .await?;
            }
            Err(DispatchError::Transient(_)) if settlement.started_turn.is_some() => {
                // The runtime may have accepted it: only reconcile's proof of non-execution may retry a Send.
                report.retryable += 1;
            }
            Err(DispatchError::Transient(_)) if settlement.restart_turn.is_some() => {
                let (intent_key, claim_generation) =
                    (settlement.intent_key, settlement.claim_generation);
                self.settle(move |tx| restart_transient(tx, &intent_key, claim_generation))
                    .await?;
                report.retryable += 1;
            }
            Err(DispatchError::NotExecuted(reason)) if settlement.restart_turn.is_some() => {
                self.end_restart(settlement, reason, true, report).await?;
            }
            Err(DispatchError::Permanent(reason)) if settlement.restart_turn.is_some() => {
                self.end_restart(settlement, reason, false, report).await?;
            }
            Err(DispatchError::Transient(_)) => {
                let (intent_key, claim_generation) =
                    (settlement.intent_key, settlement.claim_generation);
                self.settle(move |tx| requeue_claim(tx, &intent_key, claim_generation))
                    .await?;
                report.retryable += 1;
            }
            Err(DispatchError::Permanent(reason) | DispatchError::NotExecuted(reason)) => {
                if self
                    .settle(move |tx| fail_dispatched(tx, settlement, reason))
                    .await?
                {
                    report.failed += 1;
                }
            }
        }
        Ok(())
    }

    /// Fails or retries a restart that never ran; its released attempt may be gating queued Sends, so wake the worker.
    async fn end_restart(
        &self,
        settlement: ClaimSettlement,
        reason: String,
        retryable: bool,
        report: &mut AgentOutboxReport,
    ) -> Result<(), Status> {
        let end = self
            .settle(move |tx| fail_restart(tx, settlement, reason, retryable))
            .await?;
        end.count(report);
        if end != RestartEnd::Moved {
            self.outbox_notify.notify_one();
        }
        Ok(())
    }

    async fn settle<R: Send + 'static>(
        &self,
        decide: impl FnOnce(&mut Tx) -> Result<R, crate::error::Rejection> + Send + 'static,
    ) -> Result<R, Status> {
        self.host(decide).await?.map_err(issue_status)
    }

    /// Resolves once the outbox worker is blocked, parked or in backoff, with no wake pending on its armed notify.
    pub async fn outbox_worker_parked(&self) {
        self.outbox_parked.notified().await;
    }

    /// Spawns the exclusive background outbox worker for this daemon; returns `None` if one is already active.
    pub fn spawn_agent_outbox_worker(
        self: &Arc<Self>,
        runner: Arc<dyn AgentRunner>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(self.spawn_agent_outbox_worker_inner(
            runner,
            Arc::new(OpenGate),
            OutboxRetry::default(),
            None,
        ))
    }

    /// The gated worker with a caller-owned stop; the caller stops and joins it before storage closes.
    pub fn spawn_stoppable_gated_outbox_worker(
        self: &Arc<Self>,
        runner: Arc<dyn AgentRunner>,
        gate: Arc<dyn DispatchGate>,
        retry: OutboxRetry,
    ) -> Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)> {
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = self.spawn_agent_outbox_worker_inner(runner, gate, retry, Some(stop_rx));
        Some((stop_tx, handle))
    }

    /// `spawn_agent_outbox_worker` behind `gate` with an explicit retry backoff.
    pub fn spawn_gated_agent_outbox_worker(
        self: &Arc<Self>,
        runner: Arc<dyn AgentRunner>,
        gate: Arc<dyn DispatchGate>,
        retry: OutboxRetry,
    ) -> Option<tokio::task::JoinHandle<()>> {
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(self.spawn_agent_outbox_worker_inner(runner, gate, retry, None))
    }

    pub(crate) fn try_spawn_configured_outbox_worker(
        self: &Arc<Self>,
    ) -> Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)> {
        self.spawn_configured_outbox_worker(Arc::new(OpenGate))
    }

    /// Spawns the configured runner's exclusive worker behind `gate`; `None` without a runner or if one is active.
    pub fn spawn_configured_outbox_worker(
        self: &Arc<Self>,
        gate: Arc<dyn DispatchGate>,
    ) -> Option<(watch::Sender<bool>, tokio::task::JoinHandle<()>)> {
        let runner = self.agent_runner.clone()?;
        self.active_outbox_workers
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = self.spawn_agent_outbox_worker_inner(
            runner,
            gate,
            OutboxRetry::default(),
            Some(stop_rx),
        );
        Some((stop_tx, handle))
    }

    fn spawn_agent_outbox_worker_inner(
        self: &Arc<Self>,
        runner: Arc<dyn AgentRunner>,
        gate: Arc<dyn DispatchGate>,
        retry: OutboxRetry,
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
                    result = daemon.drain_agent_outbox_owned(runner.as_ref(), &gate) => result,
                };
                match drained {
                    Ok(report) => {
                        if report.retryable > 0 {
                            retry_delay = Some(retry.next(retry_delay));
                        } else {
                            retry_delay = None;
                        }
                    }
                    Err(status) => {
                        if worker_stopped(&daemon_shutdown, &local_stop) {
                            break;
                        }
                        tracing::warn!(%status, "agent outbox drain failed; retrying");
                        retry_delay = Some(retry.next(retry_delay));
                    }
                }
                if worker_stopped(&daemon_shutdown, &local_stop) {
                    break;
                }
                // A wake that landed during the drain (or a stale permit) re-drains now; only a real block signals idle.
                let woken = tokio::select! {
                    biased;
                    _ = &mut notified => true,
                    _ = std::future::ready(()) => false,
                };
                if woken {
                    continue;
                }
                daemon.outbox_parked.notify_one();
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
    let rule_id = ref_id(&watcher.rule_ref);
    let agent_id = watcher.root_id.clone();
    let next_state = match action {
        v1::WatcherAction::Enable => AgentState::Waiting,
        v1::WatcherAction::Disable | v1::WatcherAction::Remove => AgentState::Stopped,
    };
    let (rev, result) = if action == v1::WatcherAction::Remove {
        tx.remove::<v1::Watcher>(&watcher_id);
        if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id).filter(|m| !m.is_empty())
        {
            let internal = tx.internal();
            internal
                .removed_watcher_missions
                .insert(watcher_id.clone(), mission_id);
            internal.removed_watcher_targets.insert(
                watcher_id.clone(),
                crate::state::RemovedWatcherTarget {
                    root_id: agent_id.clone(),
                    rule_id: rule_id.clone(),
                    generation: 0,
                    mission_id: String::new(),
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
    watchers::on_set_watcher(tx, &watcher_id, action)?;
    set_agent_state(tx, &agent_id, next_state)?;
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
    if !pause {
        let members: Vec<String> = tx
            .internal_ref()
            .agents
            .iter()
            .filter(|(_, meta)| meta.mission_id == mission_id)
            .map(|(id, _)| id.clone())
            .collect();
        for agent_id in members {
            waves::on_parent_resumed(tx, &agent_id)?;
        }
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
    use super::{
        AgentOutboxPayload, ENVELOPE_ROTATION, RestartEnvelopes, RestartPhase, RestartProgress,
        RestartRotation, SeedAck, SeedDelivery, restart_intent_key, steer_intent_key,
        with_envelope,
    };
    use crate::state::{ActiveAttempt, AttemptKey, AttemptKind, AttemptPhase};

    const LEGACY_RESTART: &str = r#"{"kind":"restart_agent","agent_id":"a1","thread_id":"t1","turn_id":"turn-1","turn_generation":1,"context_policy":0,"command_id":"cid-1","actor":"principal-shared","target_bytes":[],"result_ref_bytes":[],"revision":1}"#;

    #[test]
    fn restart_payload_without_envelopes_decodes() {
        let payload: AgentOutboxPayload = serde_json::from_str(LEGACY_RESTART).expect("payload");
        assert!(matches!(
            payload,
            AgentOutboxPayload::RestartAgent { ref agent_id, .. } if agent_id == "a1"
        ));
        let envelopes: RestartEnvelopes = serde_json::from_str(LEGACY_RESTART).expect("envelopes");
        assert_eq!(envelopes, RestartEnvelopes::default());
    }

    #[test]
    fn seed_phases_carry_attempt_and_ack() {
        let attempt = ActiveAttempt {
            intent_key: "restart:a1".into(),
            turn_id: "t".into(),
            turn_generation: 2,
            kind: AttemptKind::Seed,
            key: AttemptKey::default(),
            session_gen: 3,
            session_bind_token: "tok".into(),
            pin_generation: 5,
            phase: AttemptPhase::Reserved,
        };
        for phase in [
            RestartPhase::Seeding(SeedDelivery {
                attempt,
                delivered_through: 9,
            }),
            RestartPhase::Seeded(SeedAck {
                runtime_ack_id: "ack".into(),
                provider_turn_id: Some("p1".into()),
                claim_generation: 2,
            }),
        ] {
            let progress = RestartProgress {
                phase,
                seed_attempts: 1,
            };
            let back: RestartProgress =
                serde_json::from_slice(&serde_json::to_vec(&progress).unwrap()).unwrap();
            assert_eq!(back, progress);
        }
    }

    #[test]
    fn restart_envelopes_round_trip_beside_payload() {
        let rotation = RestartRotation {
            rotation_gen: 2,
            target_session_gen: 3,
            seed_ref: "rotation-seed:a1:2".into(),
            retry: 1,
        };
        let stamped = with_envelope(LEGACY_RESTART.as_bytes(), ENVELOPE_ROTATION, &rotation)
            .expect("stamped");
        let stamped = with_envelope(
            &stamped,
            "progress",
            &RestartProgress {
                phase: RestartPhase::Retired,
                seed_attempts: 1,
            },
        )
        .expect("stamped");
        serde_json::from_slice::<AgentOutboxPayload>(&stamped).expect("payload ignores envelopes");
        let envelopes: RestartEnvelopes = serde_json::from_slice(&stamped).expect("envelopes");
        assert_eq!(envelopes.rotation, Some(rotation));
        assert_eq!(envelopes.origin, None);
        assert_eq!(
            envelopes.progress,
            Some(RestartProgress {
                phase: RestartPhase::Retired,
                seed_attempts: 1,
            })
        );
    }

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
