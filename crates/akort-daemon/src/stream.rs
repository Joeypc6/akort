use std::collections::HashMap;
use std::sync::Arc;

use akort_proto::v1;
use akort_proto::v1::client_frame::Frame as ClientFrame;
use akort_proto::v1::event::Change;
use akort_proto::v1::server_frame::Frame;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_stream::{Stream, StreamExt};
use tonic::Status;

use crate::daemon::{Actor, AkortDaemon};
use crate::state::{DaemonState, ref_id};
use crate::storage::{change_identity, read_events};

const OUTBOUND_DEPTH: usize = 256;
const REPLAY_PAGE: usize = 512;

pub type Outbound = tokio_stream::wrappers::ReceiverStream<Result<v1::ServerFrame, Status>>;

fn collection_matches(collection: &str, kind: &str) -> bool {
    if collection.is_empty() || collection == "*" || collection == kind {
        return true;
    }
    match collection {
        "plan" => matches!(
            kind,
            "plan_nodes"
                | "findings"
                | "edges"
                | "file_locks"
                | "milestones"
                | "landing_stages"
                | "structural_changes"
        ),
        "routing" => matches!(
            kind,
            "pins"
                | "accounts"
                | "route_events"
                | "policies"
                | "fallback_entries"
                | "harnesses"
                | "models"
                | "pools"
                | "roles"
                | "quotas"
                | "usage"
        ),
        "recovery" => matches!(kind, "recovery_batches" | "recovery_leads"),
        _ => false,
    }
}

fn thread_owner<'a>(state: &'a DaemonState, thread_id: &str) -> Option<(&'a str, Option<&'a str>)> {
    state
        .tables
        .agents
        .iter()
        .find(|(_, agent)| agent.thread_id == thread_id)
        .map(|(agent_id, _)| {
            let mission = state
                .internal
                .agents
                .get(agent_id)
                .map(|meta| meta.mission_id.as_str());
            (agent_id.as_str(), mission)
        })
}

fn is_agent_in_subtree(state: &DaemonState, agent_id: &str, root_id: &str) -> bool {
    let mut current = Some(agent_id);
    for _ in 0..10_000 {
        let Some(id) = current else {
            return false;
        };
        if id == root_id {
            return true;
        }
        current = state
            .tables
            .agents
            .get(id)
            .and_then(|agent| agent.parent_id.as_deref());
    }
    false
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|s| !s.is_empty())
}

fn target_matches(state: &DaemonState, target: &v1::Target, change: &Change) -> bool {
    let want_mission = non_empty(&target.mission_id);
    let want_thread = non_empty(&target.thread_id);
    let want_entity = non_empty(&target.entity_id);
    let want_node = non_empty(&target.node_id);
    if want_mission.is_none()
        && want_thread.is_none()
        && want_entity.is_none()
        && want_node.is_none()
    {
        return true;
    }

    let (kind, id) = change_identity(change);
    let mut mission: Option<&str> = None;
    let mut thread: Option<&str> = None;
    let mut node: Option<&str> = None;
    let mut entity_ok = want_entity.is_none();
    let mut allow_deleted_scope_fallback = false;

    match change {
        Change::Agent(agent) => {
            mission = state
                .internal
                .agents
                .get(&id)
                .map(|meta| meta.mission_id.as_str());
            thread = Some(agent.thread_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || is_agent_in_subtree(state, &id, want);
            }
        }
        Change::Mission(m) => {
            mission = Some(id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || m.root_id == want;
            }
        }
        Change::Wave(wave) => {
            mission = state
                .internal
                .agents
                .get(&wave.parent_id)
                .map(|meta| meta.mission_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want
                    || wave.parent_id == want
                    || is_agent_in_subtree(state, &wave.parent_id, want);
            }
        }
        Change::QueueItem(item) => {
            let owner = thread_owner(state, &item.thread_id);
            mission = owner.and_then(|(_, m)| m);
            thread = Some(item.thread_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || owner.is_some_and(|(agent, _)| agent == want);
            }
        }
        Change::TranscriptItem(item) => {
            let owner = thread_owner(state, &item.thread_id);
            mission = owner.and_then(|(_, m)| m);
            thread = Some(item.thread_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || owner.is_some_and(|(agent, _)| agent == want);
            }
        }
        Change::OwnerRequest(req) => {
            mission = state
                .internal
                .agents
                .get(&req.source_id)
                .map(|meta| meta.mission_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || req.source_id == want;
            }
        }
        Change::PlanNode(plan_node) => {
            mission = state
                .internal
                .nodes
                .get(&plan_node.id)
                .map(|meta| meta.mission_id.as_str());
            node = Some(plan_node.id.as_str());
            if let Some(want) = want_entity {
                entity_ok = plan_node.id == want;
            }
        }
        Change::Finding(finding) => {
            mission = state
                .internal
                .nodes
                .get(&finding.lane_id)
                .map(|meta| meta.mission_id.as_str());
            node = Some(finding.lane_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || finding.lane_id == want;
            }
        }
        Change::Pin(pin) => {
            mission = state
                .internal
                .agents
                .get(&pin.agent_id)
                .map(|meta| meta.mission_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = pin.agent_id == want || pin.account_key == want;
            }
        }
        Change::RouteEvent(route) => {
            mission = state
                .internal
                .agents
                .get(&route.agent_id)
                .map(|meta| meta.mission_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = id == want || route.agent_id == want;
            }
        }
        Change::Account(_) | Change::Environment(_) => {
            if let Some(want) = want_entity {
                entity_ok = id == want;
            }
        }
        Change::Receipt(receipt) => {
            let t = receipt.target.as_ref();
            mission = t.and_then(|t| non_empty(&t.mission_id));
            thread = t.and_then(|t| non_empty(&t.thread_id));
            node = t.and_then(|t| non_empty(&t.node_id));
            if let Some(want) = want_entity {
                entity_ok = receipt.client_request_id == want
                    || t.and_then(|t| non_empty(&t.entity_id)) == Some(want);
            }
        }
        Change::RecoveryBatch(batch) => {
            if let Some(want) = want_entity {
                entity_ok = batch.recovery_id == want;
            }
        }
        Change::RecoveryLead(lead) => {
            mission = state
                .internal
                .agents
                .get(&lead.lead_id)
                .map(|meta| meta.mission_id.as_str());
            if let Some(want) = want_entity {
                entity_ok = lead.lead_id == want || lead.recovery_id == want || id == want;
            }
        }
        Change::Deleted(r) => {
            match kind.as_str() {
                "missions" => mission = Some(r.id.as_str()),
                "agents" => {
                    mission = state
                        .internal
                        .agents
                        .get(&r.id)
                        .map(|meta| meta.mission_id.as_str());
                }
                "plan_nodes" => {
                    node = Some(r.id.as_str());
                    mission = state
                        .internal
                        .nodes
                        .get(&r.id)
                        .map(|meta| meta.mission_id.as_str());
                    allow_deleted_scope_fallback = true;
                }
                "queue" | "transcript" => {
                    allow_deleted_scope_fallback = true;
                }
                _ => {}
            }
            if let Some(want) = want_entity {
                entity_ok = r.id == want;
            }
        }
        Change::Invalidated(r) => {
            match kind.as_str() {
                "missions" => mission = Some(r.id.as_str()),
                "agents" => {
                    mission = state
                        .internal
                        .agents
                        .get(&r.id)
                        .map(|meta| meta.mission_id.as_str());
                    thread = state
                        .get::<v1::Agent>(&r.id)
                        .map(|agent| agent.thread_id.as_str());
                }
                "plan_nodes" => {
                    node = Some(r.id.as_str());
                    mission = state
                        .internal
                        .nodes
                        .get(&r.id)
                        .map(|meta| meta.mission_id.as_str());
                }
                "todos" => {
                    if let Some(todo) = state.get::<v1::Todo>(&r.id) {
                        mission = state
                            .internal
                            .agents
                            .get(&todo.agent_id)
                            .map(|meta| meta.mission_id.as_str());
                        if let Some(want) = want_entity {
                            entity_ok = r.id == want || todo.agent_id == want;
                        }
                    }
                }
                _ => {}
            }
            if !entity_ok && let Some(want) = want_entity {
                entity_ok = r.id == want || ref_id(&Some(r.clone())) == want;
            }
        }
    }

    let mission_ok = match want_mission {
        None => true,
        Some(want) => match mission {
            Some(have) => have == want,
            None => allow_deleted_scope_fallback,
        },
    };
    let thread_ok = match want_thread {
        None => true,
        Some(want) => match thread {
            Some(have) => have == want,
            None => allow_deleted_scope_fallback,
        },
    };
    let node_ok = match want_node {
        None => true,
        Some(want) => node == Some(want),
    };
    mission_ok && thread_ok && entity_ok && node_ok
}

pub fn matches(
    state: &DaemonState,
    collection: &str,
    filter: &str,
    target: Option<&v1::Target>,
    event: &v1::Event,
) -> bool {
    let Some(change) = &event.change else {
        return false;
    };
    let (kind, id) = change_identity(change);
    if !collection_matches(collection, &kind) {
        return false;
    }
    if !filter.is_empty() && !id.starts_with(filter) {
        return false;
    }
    target.is_none_or(|t| target_matches(state, t, change))
}

struct Interest {
    generation: u64,
    acked: u64,
    task: JoinHandle<()>,
}

pub fn sync_events<S>(daemon: Arc<AkortDaemon>, actor: Actor, inbound: S) -> Outbound
where
    S: Stream<Item = Result<v1::ClientFrame, Status>> + Send + Unpin + 'static,
{
    let (out, rx) = mpsc::channel(OUTBOUND_DEPTH);
    tokio::spawn(run(daemon, actor, inbound, out));
    tokio_stream::wrappers::ReceiverStream::new(rx)
}

async fn run<S>(
    daemon: Arc<AkortDaemon>,
    actor: Actor,
    mut inbound: S,
    out: mpsc::Sender<Result<v1::ServerFrame, Status>>,
) where
    S: Stream<Item = Result<v1::ClientFrame, Status>> + Send + Unpin + 'static,
{
    // Subscribe before checking revocation so no commit between the two is missed.
    let mut revocations = daemon.store.events.subscribe();
    if daemon.is_device_revoked(&actor.device) {
        let _ = out
            .send(Err(Status::permission_denied("device revoked")))
            .await;
        return;
    }
    let mut interests: HashMap<String, Interest> = HashMap::new();
    loop {
        tokio::select! {
            biased;
            batch = revocations.recv() => {
                match batch {
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                        if daemon.is_device_revoked(&actor.device) {
                            for interest in interests.into_values() {
                                interest.task.abort();
                            }
                            let _ = out
                                .send(Err(Status::permission_denied("device revoked")))
                                .await;
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            frame = inbound.next() => {
                let Some(Ok(frame)) = frame else {
                    break;
                };
                if daemon.is_device_revoked(&actor.device) {
                    for interest in interests.into_values() {
                        interest.task.abort();
                    }
                    let _ = out
                        .send(Err(Status::permission_denied("device revoked")))
                        .await;
                    return;
                }
                match frame.frame {
                    Some(ClientFrame::Subscribe(request)) => {
                        let environment = request
                            .target
                            .as_ref()
                            .map(|t| t.environment_id.as_str())
                            .unwrap_or_default();
                        if environment != daemon.environment_id() {
                            let _ = out
                                .send(Err(Status::not_found(
                                    "stream environment is not served by this host",
                                )))
                                .await;
                            break;
                        }
                        if request.interest_id.is_empty() {
                            let _ = out
                                .send(Err(Status::invalid_argument("interest_id is required")))
                                .await;
                            break;
                        }
                        if let Some(existing) = interests.get(&request.interest_id) {
                            if request.generation <= existing.generation {
                                continue;
                            }
                            existing.task.abort();
                        }
                        let id = request.interest_id.clone();
                        let generation = request.generation;
                        let task = tokio::spawn(serve_interest(
                            daemon.clone(),
                            actor.device.clone(),
                            request,
                            out.clone(),
                        ));
                        interests.insert(
                            id,
                            Interest {
                                generation,
                                acked: 0,
                                task,
                            },
                        );
                    }
                    Some(ClientFrame::Ack(ack)) => {
                        if let Some(interest) = interests.get_mut(&ack.interest_id)
                            && interest.generation == ack.generation
                        {
                            interest.acked = interest.acked.max(ack.cursor);
                            tracing::trace!(interest = %ack.interest_id, cursor = interest.acked, "ack");
                        }
                    }
                    Some(ClientFrame::Close(close)) => {
                        if interests
                            .get(&close.interest_id)
                            .is_some_and(|interest| interest.generation == close.generation)
                            && let Some(interest) = interests.remove(&close.interest_id)
                        {
                            interest.task.abort();
                        }
                    }
                    None => {
                        let _ = out
                            .send(Err(Status::invalid_argument("empty client frame")))
                            .await;
                        break;
                    }
                }
            }
        }
    }
    for interest in interests.into_values() {
        interest.task.abort();
    }
}

async fn send(out: &mpsc::Sender<Result<v1::ServerFrame, Status>>, frame: Frame) -> bool {
    out.send(Ok(v1::ServerFrame { frame: Some(frame) }))
        .await
        .is_ok()
}

async fn serve_interest(
    daemon: Arc<AkortDaemon>,
    device_id: String,
    request: v1::SubscribeRequest,
    out: mpsc::Sender<Result<v1::ServerFrame, Status>>,
) {
    let interest_id = request.interest_id.clone();
    let generation = request.generation;
    // Subscribe before reading the head so no commit between the two is missed.
    let mut live = daemon.store.events.subscribe();
    if daemon.is_device_revoked(&device_id) {
        return;
    }
    let head = daemon.head();
    let same_epoch = request
        .stream_epoch
        .as_deref()
        .is_none_or(|epoch| epoch == daemon.stream_epoch());
    let start = match request.after_cursor {
        Some(after) if same_epoch && after <= head => after,
        _ => head,
    };
    if !send(
        &out,
        Frame::Ready(v1::SubscribeReady {
            interest_id: interest_id.clone(),
            generation,
            snapshot_cursor: start,
        }),
    )
    .await
    {
        return;
    }
    let delta = |cursor: u64, event: v1::Event| {
        Frame::Delta(v1::DeltaFrame {
            cursor,
            interest_id: interest_id.clone(),
            generation,
            event: Some(event),
        })
    };
    let gap = |from: u64, to: u64, reason: &str| {
        Frame::Gap(v1::GapFrame {
            interest_id: interest_id.clone(),
            generation,
            from_cursor: from,
            to_cursor: to,
            reason: reason.to_owned(),
        })
    };
    let caught_up = |cursor: u64| {
        Frame::CaughtUp(v1::CaughtUpFrame {
            interest_id: interest_id.clone(),
            generation,
            cursor,
        })
    };
    let mut last = start;
    while last < head {
        if daemon.is_device_revoked(&device_id) {
            return;
        }
        let env = daemon.environment_id().to_owned();
        let epoch = daemon.stream_epoch().to_owned();
        let after = last;
        let page = daemon
            .store
            .read_sql(move |conn| read_events(conn, &env, &epoch, after, head, REPLAY_PAGE))
            .await;
        let events = match page {
            Ok(events) if !events.is_empty() => events,
            _ => {
                let _ = send(&out, gap(last, head, "replay_unavailable")).await;
                return;
            }
        };
        for (cursor, event) in events {
            if daemon.is_device_revoked(&device_id) {
                return;
            }
            let matched = daemon.read(|state| {
                matches(
                    state,
                    &request.collection,
                    &request.filter,
                    request.target.as_ref(),
                    &event,
                )
            });
            if matched && !send(&out, delta(cursor, event)).await {
                return;
            }
            last = cursor;
        }
    }
    if daemon.is_device_revoked(&device_id) || !send(&out, caught_up(head)).await {
        return;
    }
    last = head;
    loop {
        match live.recv().await {
            Ok(batch) => {
                if daemon.is_device_revoked(&device_id) {
                    return;
                }
                if batch.head <= last {
                    continue;
                }
                for (cursor, event) in batch.events.iter() {
                    if *cursor <= last {
                        continue;
                    }
                    let matched = daemon.read(|state| {
                        matches(
                            state,
                            &request.collection,
                            &request.filter,
                            request.target.as_ref(),
                            event,
                        )
                    });
                    if matched && !send(&out, delta(*cursor, event.clone())).await {
                        return;
                    }
                }
                last = batch.head;
                if daemon.is_device_revoked(&device_id) || !send(&out, caught_up(last)).await {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                if daemon.is_device_revoked(&device_id) {
                    return;
                }
                let _ = send(&out, gap(last, daemon.head(), "overflow")).await;
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}
