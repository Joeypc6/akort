//! Mission, tree and queue decisions plus ⌘K search. Pure functions of the projection and the command.

use akort_proto::v1;
use akort_proto::v1::{AgentState, IssueCode};

use crate::clock::ts;
use crate::error::{conflict_with, invalid, issue, not_found, revision_conflict};
use crate::scheduler;
use crate::state::{AgentMeta, DaemonState, MissionMeta, agent_state, ref_id};
use crate::storage::{Accepted, Decision, Tx};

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
    if request.goal.trim().is_empty() {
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
    let mission_id = tx.next_id("mission");
    let root_id = tx.next_id("agent");
    let root = v1::Agent {
        r#ref: Some(tx.make_ref("agents", &root_id, 1)),
        parent_id: None,
        thread_id: format!("thread-{root_id}"),
        title: "Coordinator".to_owned(),
        role_key: "coordinator".to_owned(),
        state: Some(AgentState::Running as i32),
        stage_ref: Some(stages.clone()),
        execution_environment_id: tx.env.to_owned(),
        ..Default::default()
    };
    let env = tx.env.to_owned();
    tx.internal().agents.insert(
        root_id.clone(),
        AgentMeta {
            mission_id: mission_id.clone(),
            turn_id: format!("turn-{root_id}-1"),
            ..Default::default()
        },
    );
    tx.put(root);
    tx.internal().missions.insert(
        mission_id.clone(),
        MissionMeta {
            owner_epoch: 1,
            owner_environment_id: env,
            checkpoint: None,
        },
    );
    let mission = v1::Mission {
        r#ref: Some(tx.make_ref("missions", &mission_id, 1)),
        project_id,
        root_id,
        title: request.goal.clone(),
        stage_ref: Some(stages),
        pause_phase: Some(v1::PausePhase::Live as i32),
        ..Default::default()
    };
    let result = mission.r#ref.clone();
    tx.put(mission);
    refresh_mission(tx, &mission_id);
    Ok(Accepted::intent(1, result))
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
fn verify_staged_message(
    tx: &Tx,
    message: &v1::Ref,
    consumer: &v1::Target,
) -> Result<(), crate::error::Rejection> {
    if message.kind == crate::staging::STAGED_BATCH_KIND {
        crate::staging::read_sealed(tx, message, v1::StagePurpose::MessageBody, consumer)?;
    }
    Ok(())
}

const MAX_INLINE_EXCERPT: usize = 64 * 1024;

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
    let busy = matches!(
        agent_state(&agent),
        Some(AgentState::Running | AgentState::Waiting | AgentState::NeedsYou | AgentState::Queued)
    );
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
    verify_staged_message(tx, &message, &stored_target)?;
    let id = tx.next_id("queue");
    let order_key = format!("{:012}", tx.internal_ref().sequence);
    let item = v1::QueueItem {
        r#ref: Some(tx.make_ref("queue", &id, 1)),
        thread_id: agent.thread_id.clone(),
        order_key,
        message_ref: Some(message),
        origin_device: tx.device.to_owned(),
        held: false,
        claim_id: None,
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
            verify_staged_message(tx, message, &stored_target)?;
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
            let mut moved_rev = 0;
            for (index, mut other) in ordered.into_iter().enumerate() {
                let key = format!("{index:012}");
                if other.order_key != key {
                    other.order_key = key;
                    let rev = bump(&mut other.r#ref);
                    if ref_id(&other.r#ref) == request.item_id {
                        moved_rev = rev;
                    }
                    tx.put(other);
                }
            }
            return Ok(Accepted::completed(moved_rev, item.r#ref));
        }
    }
    let rev = bump(&mut item.r#ref);
    let result = item.r#ref.clone();
    tx.put(item);
    Ok(Accepted::completed(rev, result))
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

fn stop_one(tx: &mut Tx, agent_id: &str) -> bool {
    let Some(agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return false;
    };
    if matches!(
        agent_state(&agent),
        Some(AgentState::Done | AgentState::Failed | AgentState::Stopped)
    ) {
        return false;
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
    scheduler::release_pin(tx, agent_id, v1::RouteEventKind::Stopped, "explicit_stop");
    true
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
    stop_one(tx, &agent_id);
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
    let stopped = members.iter().filter(|(id, _)| stop_one(tx, id)).count() as u64;
    if let Some(mission_id) = mission_of_agent(tx.state(), &scope.id) {
        refresh_mission(tx, &mission_id);
    }
    Ok(Accepted::completed(stopped, Some(scope)))
}

pub(crate) fn stop_all(tx: &mut Tx, request: &v1::StopAllRequest) -> Decision {
    let scope = request.scope_ref.clone().ok_or_else(invalid)?;
    if scope.kind != "missions" || tx.get::<v1::Mission>(&scope.id).is_none() {
        return Err(invalid());
    }
    let members: Vec<String> = tx
        .internal_ref()
        .agents
        .iter()
        .filter(|(_, meta)| meta.mission_id == scope.id)
        .map(|(id, _)| id.clone())
        .collect();
    let stopped = members.iter().filter(|id| stop_one(tx, id)).count() as u64;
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

fn set_pause(tx: &mut Tx, meta_field: &Option<v1::CommandMeta>, pause: bool) -> Decision {
    let mission_id = required(target(meta_field)?.mission_id.as_ref())?;
    let mut mission = tx
        .get::<v1::Mission>(&mission_id)
        .cloned()
        .ok_or_else(not_found)?;
    expect_revision(meta_field, revision(&mission.r#ref))?;
    let next = match (pause, pause_phase(&mission)) {
        (true, v1::PausePhase::Live | v1::PausePhase::Resuming) => {
            let remote_participant = tx.internal_ref().agents.iter().any(|(id, meta)| {
                meta.mission_id == mission_id
                    && tx.get::<v1::Agent>(id).is_some_and(|agent| {
                        agent.execution_environment_id != tx.env
                            && tx
                                .get::<v1::Environment>(&agent.execution_environment_id)
                                .is_some_and(|env| env.stale_since.is_some())
                    })
            });
            if remote_participant {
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
    Ok(Accepted::completed(rev, result))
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
