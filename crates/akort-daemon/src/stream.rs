//! `EventStreamService.SyncEvents`: one environment per stream, independent `(interest_id,
//! generation)` interests multiplexed on the environment cursor chain.

use std::collections::HashMap;
use std::sync::Arc;

use akort_proto::v1;
use akort_proto::v1::client_frame::Frame as ClientFrame;
use akort_proto::v1::server_frame::Frame;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_stream::{Stream, StreamExt};
use tonic::Status;

use crate::daemon::AkortDaemon;
use crate::storage::{change_identity, read_events};

const OUTBOUND_DEPTH: usize = 256;
const REPLAY_PAGE: usize = 512;

pub type Outbound = tokio_stream::wrappers::ReceiverStream<Result<v1::ServerFrame, Status>>;

/// `collection` names an entity kind (`agents`, `plan_nodes`, `recovery_batches`, ...) or `*`; a
/// non-empty `filter` is an aggregate ID prefix.
pub fn matches(collection: &str, filter: &str, event: &v1::Event) -> bool {
    let Some(change) = &event.change else {
        return false;
    };
    let (kind, id) = change_identity(change);
    (collection.is_empty() || collection == "*" || collection == kind)
        && (filter.is_empty() || id.starts_with(filter))
}

struct Interest {
    generation: u64,
    acked: u64,
    task: JoinHandle<()>,
}

pub fn sync_events<S>(daemon: Arc<AkortDaemon>, inbound: S) -> Outbound
where
    S: Stream<Item = Result<v1::ClientFrame, Status>> + Send + Unpin + 'static,
{
    let (out, rx) = mpsc::channel(OUTBOUND_DEPTH);
    tokio::spawn(run(daemon, inbound, out));
    tokio_stream::wrappers::ReceiverStream::new(rx)
}

async fn run<S>(
    daemon: Arc<AkortDaemon>,
    mut inbound: S,
    out: mpsc::Sender<Result<v1::ServerFrame, Status>>,
) where
    S: Stream<Item = Result<v1::ClientFrame, Status>> + Send + Unpin + 'static,
{
    let mut interests: HashMap<String, Interest> = HashMap::new();
    while let Some(frame) = inbound.next().await {
        let Ok(frame) = frame else {
            break;
        };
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
                let task = tokio::spawn(serve_interest(daemon.clone(), request, out.clone()));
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
    request: v1::SubscribeRequest,
    out: mpsc::Sender<Result<v1::ServerFrame, Status>>,
) {
    let interest_id = request.interest_id.clone();
    let generation = request.generation;
    // Subscribe before reading the head so no commit between the two is missed.
    let mut live = daemon.store.events.subscribe();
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
            if matches(&request.collection, &request.filter, &event)
                && !send(&out, delta(cursor, event)).await
            {
                return;
            }
            last = cursor;
        }
    }
    if !send(&out, caught_up(head)).await {
        return;
    }
    last = head;
    loop {
        match live.recv().await {
            Ok(batch) => {
                if batch.head <= last {
                    continue;
                }
                for (cursor, event) in batch.events.iter() {
                    if *cursor > last
                        && matches(&request.collection, &request.filter, event)
                        && !send(&out, delta(*cursor, event.clone())).await
                    {
                        return;
                    }
                }
                last = batch.head;
                if !send(&out, caught_up(last)).await {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let _ = send(&out, gap(last, daemon.head(), "overflow")).await;
                return;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}
