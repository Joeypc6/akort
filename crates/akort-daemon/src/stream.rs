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
use crate::state::DaemonState;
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
                | "mcp_servers"
        ),
        "environments" => matches!(kind, "environments" | "routes" | "devices" | "handoffs"),
        "prs" => matches!(kind, "prs" | "pr_checks" | "review_threads"),
        "recovery" => matches!(kind, "recovery_batches" | "recovery_leads"),
        _ => false,
    }
}

/// Where an event belongs, fixed at commit (a deletion keeps its row's last scope) for live and replay.
#[derive(Clone, PartialEq, prost::Message)]
pub struct EventScope {
    #[prost(string, optional, tag = "1")]
    pub mission_id: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub thread_id: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub node_id: Option<String>,
    /// Every entity an entity-targeted interest may name to receive this event (owners, ancestors).
    #[prost(string, repeated, tag = "4")]
    pub entities: Vec<String>,
}

fn agent_mission(state: &DaemonState, agent_id: &str) -> Option<String> {
    state
        .internal
        .agents
        .get(agent_id)
        .map(|meta| meta.mission_id.clone())
}

fn node_mission(state: &DaemonState, node_id: &str) -> Option<String> {
    state
        .internal
        .nodes
        .get(node_id)
        .map(|meta| meta.mission_id.clone())
}

fn thread_owner(state: &DaemonState, thread_id: &str) -> Option<String> {
    state
        .tables
        .agents
        .iter()
        .find(|(_, agent)| agent.thread_id == thread_id)
        .map(|(agent_id, _)| agent_id.clone())
}

/// `start` and every ancestor above it, so a subtree interest on any of them matches.
fn lineage(state: &DaemonState, start: Option<&str>) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = start.map(str::to_owned);
    while let Some(id) = current {
        if chain.len() >= 10_000 {
            break;
        }
        current = state
            .tables
            .agents
            .get(&id)
            .and_then(|agent| agent.parent_id.clone());
        chain.push(id);
    }
    chain
}

pub fn receipt_scope(receipt: &v1::Receipt) -> EventScope {
    let target = receipt.target.as_ref();
    let field = |pick: fn(&v1::Target) -> &Option<String>| {
        target.and_then(|t| non_empty(pick(t)).map(str::to_owned))
    };
    let mut entities = vec![receipt.client_request_id.clone()];
    entities.extend(field(|t| &t.entity_id));
    EventScope {
        mission_id: field(|t| &t.mission_id),
        thread_id: field(|t| &t.thread_id),
        node_id: field(|t| &t.node_id),
        entities,
    }
}

pub(crate) fn event_scope(state: &DaemonState, change: &Change) -> EventScope {
    let (kind, id) = change_identity(change);
    let mut scope = EventScope {
        entities: vec![id.clone()],
        ..Default::default()
    };
    match change {
        Change::Agent(agent) => {
            scope.mission_id = agent_mission(state, &id);
            scope.thread_id = Some(agent.thread_id.clone());
            scope
                .entities
                .extend(lineage(state, agent.parent_id.as_deref()));
        }
        Change::Mission(mission) => {
            scope.mission_id = Some(id);
            scope.entities.push(mission.root_id.clone());
        }
        Change::Wave(wave) => {
            scope.mission_id = agent_mission(state, &wave.parent_id);
            scope.entities.extend(lineage(state, Some(&wave.parent_id)));
        }
        Change::QueueItem(v1::QueueItem { thread_id, .. })
        | Change::TranscriptItem(v1::TranscriptItem { thread_id, .. }) => {
            let owner = thread_owner(state, thread_id);
            scope.mission_id = owner.as_deref().and_then(|a| agent_mission(state, a));
            scope.thread_id = Some(thread_id.clone());
            scope.entities.extend(owner);
        }
        Change::OwnerRequest(request) => {
            scope.mission_id = agent_mission(state, &request.source_id);
            scope.entities.push(request.source_id.clone());
        }
        Change::PlanNode(_) => {
            scope.mission_id = node_mission(state, &id);
            scope.node_id = Some(id);
        }
        Change::Finding(finding) => {
            scope.mission_id = node_mission(state, &finding.lane_id);
            scope.node_id = Some(finding.lane_id.clone());
            scope.entities.push(finding.lane_id.clone());
        }
        Change::Pin(pin) => {
            scope.mission_id = agent_mission(state, &pin.agent_id);
            scope.entities.push(pin.account_key.clone());
        }
        Change::RouteEvent(route) => {
            scope.mission_id = agent_mission(state, &route.agent_id);
            scope.entities.push(route.agent_id.clone());
        }
        Change::Edge(edge) => {
            scope.mission_id = node_mission(state, &edge.dependent_id)
                .or_else(|| node_mission(state, &edge.prerequisite_id));
            scope.node_id = Some(edge.dependent_id.clone());
            scope.entities.push(edge.dependent_id.clone());
            scope.entities.push(edge.prerequisite_id.clone());
        }
        Change::QuotaWindow(quota) => {
            scope.entities.push(quota.account_key.clone());
        }
        Change::ConnectionRoute(route) => {
            scope.entities.push(route.environment_id.clone());
        }
        Change::PullRequest(pr) => {
            if !pr.lane_id.is_empty() {
                scope.mission_id = node_mission(state, &pr.lane_id);
                scope.node_id = Some(pr.lane_id.clone());
                scope.entities.push(pr.lane_id.clone());
            }
        }
        Change::Account(_) | Change::Environment(_) | Change::RecoveryBatch(_) => {}
        Change::Receipt(receipt) => return receipt_scope(receipt),
        Change::RecoveryLead(lead) => {
            scope.mission_id = agent_mission(state, &lead.lead_id);
            scope.entities.push(lead.lead_id.clone());
            scope.entities.push(lead.recovery_id.clone());
        }
        Change::Deleted(r) | Change::Invalidated(r) => match kind.as_str() {
            "missions" => scope.mission_id = Some(r.id.clone()),
            "agents" => {
                scope.mission_id = agent_mission(state, &r.id);
                scope.thread_id = state
                    .get::<v1::Agent>(&r.id)
                    .map(|agent| agent.thread_id.clone());
            }
            "plan_nodes" => {
                scope.mission_id = node_mission(state, &r.id);
                scope.node_id = Some(r.id.clone());
            }
            "todos" => {
                if let Some(todo) = state.get::<v1::Todo>(&r.id) {
                    scope.mission_id = agent_mission(state, &todo.agent_id);
                    scope.entities.push(todo.agent_id.clone());
                }
            }
            "review_threads" => {
                if let Some(thread) = state.get::<v1::ReviewThread>(&r.id) {
                    scope.entities.push(thread.pr_id.clone());
                }
            }
            _ => {}
        },
    }
    scope.entities.retain(|entity| !entity.is_empty());
    scope.entities.dedup();
    scope
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|s| !s.is_empty())
}

fn target_matches(scope: &EventScope, target: &v1::Target) -> bool {
    let wants = |want: &Option<String>, have: &Option<String>| {
        non_empty(want).is_none_or(|want| have.as_deref() == Some(want))
    };
    wants(&target.mission_id, &scope.mission_id)
        && wants(&target.thread_id, &scope.thread_id)
        && wants(&target.node_id, &scope.node_id)
        && non_empty(&target.entity_id)
            .is_none_or(|want| scope.entities.iter().any(|entity| entity == want))
}

pub fn matches(
    collection: &str,
    filter: &str,
    target: Option<&v1::Target>,
    event: &v1::Event,
    scope: &EventScope,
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
    target.is_none_or(|t| target_matches(scope, t))
}

struct Interest {
    generation: u64,
    acked: u64,
    task: JoinHandle<()>,
}

pub fn sync_events<S>(
    daemon: Arc<AkortDaemon>,
    actor: Actor,
    _ctx: crate::mesh::ConnCtx,
    inbound: S,
) -> Outbound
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
        for (cursor, event, scope) in events {
            if daemon.is_device_revoked(&device_id) {
                return;
            }
            // Events committed before scopes were persisted cannot be filtered faithfully.
            let Some(scope) = scope else {
                let _ = send(&out, gap(last, head, "replay_unscoped")).await;
                return;
            };
            let matched = matches(
                &request.collection,
                &request.filter,
                request.target.as_ref(),
                &event,
                &scope,
            );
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
                for (cursor, event, scope) in batch.events.iter() {
                    if *cursor <= last {
                        continue;
                    }
                    let matched = matches(
                        &request.collection,
                        &request.filter,
                        request.target.as_ref(),
                        event,
                        scope,
                    );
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
