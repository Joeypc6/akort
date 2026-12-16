//! Opaque ciphertext relay: authenticated WS tunnel, HTTP relay POST, one ordered queue per destination.
//!
//! Transport limit: a WS frame or reassembled fragmented message over [`wire::MAX_JSON_BODY_BYTES`]
//! is a protocol error and closes the socket 1002 unparsed; a message split into more than
//! [`MAX_MESSAGE_FRAGMENTS`] frames closes it 1009. A parseable message whose ciphertext exceeds
//! [`wire::MAX_FRAME_CIPHERTEXT_BYTES`] only earns an `error` frame and a violation strike.
//!
//! Ingress memory: every inbound text message holds [`INGRESS_BUDGET_BYTES`] permits for its size
//! while it is reassembled (into an owned buffer) and handled. A message or fragment that cannot
//! get permits closes the socket 1013 at once, during the hello too; clients reconnect with
//! backoff. No reader ever waits for budget while holding received bytes.
//!
//! Delivery is acknowledged: a queued frame stays queued (and counts against the budgets) until
//! the destination acks its `seq`. A frame handed to a connection's writer belongs to that
//! connection: it becomes ack-eligible only once the outbound channel accepted the write, and it
//! stays charged until acked or until that connection is torn down (its outbound channel
//! dropped), then it is resent. Budget eviction and TTL only ever drop unsent frames. Each writer
//! keeps at most [`TUNNEL_INFLIGHT_WINDOW_BYTES`] unacked (serialized with `seq`), so actix-ws'
//! fixed outbound channel never holds more than one window per socket.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use actix_web::web::Bytes;
use actix_web::{HttpRequest, HttpResponse, web};
use actix_ws::{CloseCode, CloseReason, Item, Message, MessageStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};

use crate::crypto;
use crate::error::ApiError;
use crate::metrics::Counter;
use crate::state::AppState;
use crate::wire::{
    self, AdminNode, AdminSession, ClientFrame, Delivery, HelloFrame, RelayFrame, RelayResponse,
    ServerFrame, SessionPath, SignalKind,
};

pub const QUEUE_CAPACITY: usize = 64;
/// Reserved per-destination slots for control signals (`session_close`): they bypass the data
/// budgets so a full queue can never swallow a close, and are never evicted to make room for
/// data. Bounded by this count times `MAX_QUEUE_DESTINATIONS` tiny frames.
pub const CONTROL_SLOTS_PER_DEST: usize = 8;
/// Largest ciphertext a control signal may carry and still use a reserved slot.
const CONTROL_MAX_CIPHERTEXT_BYTES: usize = 16;
pub const QUEUE_TTL_MS: u64 = 60_000;
/// Queue cost of a frame = its serialized JSON length + decoded ciphertext length.
pub const MAX_QUEUE_BYTES_PER_DEST: usize = 8 * 1024 * 1024;
pub const MAX_QUEUE_BYTES_TOTAL: usize = 64 * 1024 * 1024;
pub const MAX_QUEUE_DESTINATIONS: usize = 4096;
/// Unacked serialized bytes one connection may have in flight; one frame is always allowed.
pub const TUNNEL_INFLIGHT_WINDOW_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CONNECTIONS: usize = 1024;
/// Bytes of inbound messages being reassembled or handled across all connections.
pub const INGRESS_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Frames (first, continuations and last) one fragmented message may span.
pub const MAX_MESSAGE_FRAGMENTS: usize = 256;
pub const SESSION_IDLE_TTL_MS: u64 = 10 * 60_000;
pub const MAX_TRACKED_SESSIONS: usize = 65_536;
pub const MAX_SESSIONS_PER_NODE: usize = 1024;
pub const RELAY_SKEW_MS: u64 = 60_000;
pub const MAX_VIOLATIONS: u32 = 3;
pub const CLOSE_VIOLATIONS: u16 = 4400;
pub const CLOSE_BAD_HELLO: u16 = 4401;
pub const CLOSE_REPLACED: u16 = 4409;
pub const HEADER_NODE_PUB: &str = "X-Akort-Node-Pub";
pub const HEADER_NODE_SIG: &str = "X-Akort-Node-Sig";
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_SWEEP_INTERVAL_MS: u64 = 60_000;

#[derive(Debug)]
struct LiveNode {
    conn_id: u64,
    environment_id: String,
    connected_since_ms: u64,
    wake: Arc<Notify>,
    /// The last `seq` this connection acked; re-acking exactly it is a harmless duplicate.
    last_ack: Option<u64>,
    _cancel: oneshot::Sender<()>,
}

#[derive(Debug)]
struct Queued {
    seq: u64,
    enqueued_at_ms: u64,
    cost: usize,
    /// Serialized length of the relayed frame (`seq` included), what the writer pushes into the
    /// outbound channel.
    wire_len: usize,
    /// The connection whose outbound channel may hold this frame; `None` while unsent.
    sent_on: Option<u64>,
    /// The channel accepted the send; until then the frame is charged but not ack-eligible.
    written: bool,
    /// Uses a reserved control slot (see [`CONTROL_SLOTS_PER_DEST`]).
    control: bool,
    frame: Arc<RelayFrame>,
}

/// Upper bound on the `"seq":<u64>,` bytes the relayed frame adds to the stored frame.
const SEQ_FIELD_MAX_BYTES: usize = r#""seq":18446744073709551615,"#.len();

/// Frames are sent strictly in order, so the sent frames are always a prefix of `frames`.
#[derive(Debug, Default)]
struct DestQueue {
    frames: VecDeque<Queued>,
    bytes: usize,
    control: usize,
}

impl DestQueue {
    fn sent_len(&self) -> usize {
        self.frames
            .iter()
            .take_while(|q| q.sent_on.is_some())
            .count()
    }

    fn pop_front(&mut self) -> usize {
        let Some(index) = (!self.frames.is_empty()).then_some(0) else {
            return 0;
        };
        self.remove_at(index).unwrap_or(0)
    }

    fn remove_at(&mut self, index: usize) -> Option<usize> {
        let queued = self.frames.remove(index)?;
        self.bytes -= queued.cost;
        self.control -= usize::from(queued.control);
        Some(queued.cost)
    }

    /// Drops the oldest unsent data frame; in-flight and control frames are never evicted.
    fn evict_unsent(&mut self) -> Option<usize> {
        let index = (self.sent_len()..self.frames.len()).find(|&i| !self.frames[i].control)?;
        self.remove_at(index)
    }

    /// Drops unsent frames past [`QUEUE_TTL_MS`]; in-flight frames wait for their ack or teardown.
    fn expire(&mut self, now_ms: u64) -> usize {
        let first_unsent = self.sent_len();
        let mut freed = 0;
        while self
            .frames
            .get(first_unsent)
            .is_some_and(|q| now_ms.saturating_sub(q.enqueued_at_ms) > QUEUE_TTL_MS)
        {
            freed += self.remove_at(first_unsent).unwrap_or(0);
        }
        freed
    }
}

/// `(session_id, lower node_id, higher node_id)`: sessions are scoped to an unordered node pair.
type SessionKey = (String, String, String);

#[derive(Debug)]
struct SessionState {
    path: SessionPath,
    last_frame_ms: u64,
}

impl SessionState {
    fn is_live(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_frame_ms) <= SESSION_IDLE_TTL_MS
    }
}

#[derive(Debug, Default)]
struct HubInner {
    nodes: HashMap<String, LiveNode>,
    queues: HashMap<String, DestQueue>,
    queued_bytes: usize,
    sessions: HashMap<SessionKey, SessionState>,
    sessions_by_node: HashMap<String, HashSet<SessionKey>>,
    last_session_sweep_ms: u64,
    next_conn_id: u64,
    next_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliverError {
    Capacity,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AckError {
    Superseded,
    /// The ack covers a `seq` that was never sent to this node.
    Invalid,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Frame {
        seq: u64,
        frame: Arc<RelayFrame>,
    },
    /// Nothing sendable now: the queue is empty or the in-flight window is full.
    Idle,
    Superseded,
}

/// A freshly registered connection; `cancelled` resolves once another connection replaces it.
#[derive(Debug)]
struct Registration {
    conn_id: u64,
    wake: Arc<Notify>,
    cancelled: oneshot::Receiver<()>,
    queued: usize,
}

/// Serialized JSON length without allocating the JSON.
fn json_len(frame: &RelayFrame) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, frame).expect("relay frames always serialize");
    count.0
}

impl HubInner {
    fn is_current(&self, node_id: &str, conn_id: u64) -> bool {
        self.nodes
            .get(node_id)
            .is_some_and(|n| n.conn_id == conn_id)
    }

    fn purge_expired(&mut self, now_ms: u64) {
        let mut freed = 0;
        self.queues.retain(|_, queue| {
            freed += queue.expire(now_ms);
            !queue.frames.is_empty()
        });
        self.queued_bytes -= freed;
    }

    /// Drops this destination's oldest unsent frames to fit; never evicts another destination's
    /// frames or any in-flight frame, so a destination full of in-flight frames gets `Capacity`.
    fn enqueue(
        &mut self,
        dest: &str,
        frame: Arc<RelayFrame>,
        wire_len: usize,
        cost: usize,
        now_ms: u64,
    ) -> Result<(), DeliverError> {
        if is_control(&frame) {
            return self.enqueue_control(dest, frame, wire_len, cost, now_ms);
        }
        if cost > MAX_QUEUE_BYTES_PER_DEST {
            return Err(DeliverError::Capacity);
        }
        let new_dest = !self.queues.contains_key(dest);
        if (new_dest && self.queues.len() >= MAX_QUEUE_DESTINATIONS)
            || self.queued_bytes + cost > MAX_QUEUE_BYTES_TOTAL
        {
            self.purge_expired(now_ms);
            if !self.queues.contains_key(dest) && self.queues.len() >= MAX_QUEUE_DESTINATIONS {
                return Err(DeliverError::Capacity);
            }
        }
        let queue = self.queues.entry(dest.to_owned()).or_default();
        let mut freed = queue.expire(now_ms);
        let over = |queue: &DestQueue, freed: usize| {
            queue.frames.len() >= QUEUE_CAPACITY
                || queue.bytes + cost > MAX_QUEUE_BYTES_PER_DEST
                || self.queued_bytes - freed + cost > MAX_QUEUE_BYTES_TOTAL
        };
        while over(queue, freed)
            && let Some(cost) = queue.evict_unsent()
        {
            freed += cost;
        }
        let still_over = over(queue, freed);
        self.queued_bytes -= freed;
        if still_over {
            if queue.frames.is_empty() {
                self.queues.remove(dest);
            }
            return Err(DeliverError::Capacity);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        queue.frames.push_back(Queued {
            seq,
            enqueued_at_ms: now_ms,
            cost,
            wire_len,
            sent_on: None,
            written: false,
            control: false,
            frame,
        });
        queue.bytes += cost;
        self.queued_bytes += cost;
        Ok(())
    }

    /// A control signal takes a reserved slot: the data budgets never refuse it, only its own.
    fn enqueue_control(
        &mut self,
        dest: &str,
        frame: Arc<RelayFrame>,
        wire_len: usize,
        cost: usize,
        now_ms: u64,
    ) -> Result<(), DeliverError> {
        if !self.queues.contains_key(dest) && self.queues.len() >= MAX_QUEUE_DESTINATIONS {
            self.purge_expired(now_ms);
            if self.queues.len() >= MAX_QUEUE_DESTINATIONS {
                return Err(DeliverError::Capacity);
            }
        }
        let queue = self.queues.entry(dest.to_owned()).or_default();
        self.queued_bytes -= queue.expire(now_ms);
        if queue.control >= CONTROL_SLOTS_PER_DEST {
            return Err(DeliverError::Capacity);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        queue.frames.push_back(Queued {
            seq,
            enqueued_at_ms: now_ms,
            cost,
            wire_len,
            sent_on: None,
            written: false,
            control: true,
            frame,
        });
        queue.control += 1;
        queue.bytes += cost;
        self.queued_bytes += cost;
        Ok(())
    }

    /// Drops idle sessions at most once per [`SESSION_SWEEP_INTERVAL_MS`]; reads filter by expiry.
    fn sweep_sessions(&mut self, now_ms: u64) {
        if now_ms.saturating_sub(self.last_session_sweep_ms) < SESSION_SWEEP_INTERVAL_MS {
            return;
        }
        self.last_session_sweep_ms = now_ms;
        let HubInner {
            sessions,
            sessions_by_node,
            ..
        } = self;
        sessions.retain(|key, s| {
            let keep = s.is_live(now_ms);
            if !keep {
                for node in [&key.1, &key.2] {
                    if let Some(set) = sessions_by_node.get_mut(node) {
                        set.remove(key);
                        if set.is_empty() {
                            sessions_by_node.remove(node);
                        }
                    }
                }
            }
            keep
        });
    }

    fn track_session(&mut self, frame: &RelayFrame, now_ms: u64) {
        self.sweep_sessions(now_ms);
        let (source, dest) = (frame.source_id(), frame.dest_id());
        let (lo, hi) = if source <= dest {
            (source, dest)
        } else {
            (dest, source)
        };
        let key = (frame.session_id().to_owned(), lo.to_owned(), hi.to_owned());
        let path_update = match frame {
            RelayFrame::Signal(s) if s.kind == SignalKind::DirectUpgraded => {
                Some(SessionPath::Direct)
            }
            RelayFrame::Signal(s) if s.kind == SignalKind::DirectLost => Some(SessionPath::Relay),
            _ => None,
        };
        if let Some(session) = self.sessions.get_mut(&key) {
            session.last_frame_ms = now_ms;
            if let Some(path) = path_update {
                session.path = path;
            }
            return;
        }
        let node_full = |node: &str| {
            self.sessions_by_node
                .get(node)
                .is_some_and(|set| set.len() >= MAX_SESSIONS_PER_NODE)
        };
        if self.sessions.len() >= MAX_TRACKED_SESSIONS || node_full(lo) || node_full(hi) {
            return;
        }
        for node in [lo, hi] {
            self.sessions_by_node
                .entry(node.to_owned())
                .or_default()
                .insert(key.clone());
        }
        self.sessions.insert(
            key,
            SessionState {
                path: path_update.unwrap_or(SessionPath::Relay),
                last_frame_ms: now_ms,
            },
        );
    }
}

#[derive(Debug)]
pub struct TunnelHub {
    inner: Mutex<HubInner>,
    connections: AtomicUsize,
    ingress: Arc<Semaphore>,
    /// Random per process; `seq` restarts with it, so receivers dedupe on `(relay_instance_id, seq)`.
    relay_instance_id: String,
}

impl Default for TunnelHub {
    fn default() -> Self {
        Self::new()
    }
}

impl TunnelHub {
    pub fn responsive(&self) -> bool {
        crate::state::lock_healthy(&self.inner)
    }

    pub fn new() -> Self {
        let mut id = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut id);
        Self {
            inner: Mutex::default(),
            connections: AtomicUsize::new(0),
            ingress: Arc::new(Semaphore::new(INGRESS_BUDGET_BYTES)),
            relay_instance_id: crypto::b64_encode(&id),
        }
    }

    pub fn relay_instance_id(&self) -> &str {
        &self.relay_instance_id
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn connected_nodes(&self) -> usize {
        self.lock().nodes.len()
    }

    fn try_reserve_connection(&self) -> bool {
        self.connections
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_CONNECTIONS).then_some(n + 1)
            })
            .is_ok()
    }

    fn release_connection(&self) {
        self.connections.fetch_sub(1, Ordering::AcqRel);
    }

    /// Connected nodes grouped by the `environment_id` from their hello, with their live sessions.
    pub fn nodes_by_environment(&self, now_ms: u64) -> BTreeMap<String, Vec<AdminNode>> {
        let inner = self.lock();
        let mut out: BTreeMap<String, Vec<AdminNode>> = BTreeMap::new();
        for (node_id, node) in &inner.nodes {
            let mut sessions: Vec<AdminSession> = inner
                .sessions_by_node
                .get(node_id)
                .into_iter()
                .flatten()
                .filter_map(|key| {
                    let s = inner.sessions.get(key).filter(|s| s.is_live(now_ms))?;
                    let peer = if &key.1 == node_id { &key.2 } else { &key.1 };
                    Some(AdminSession {
                        session_id: key.0.clone(),
                        peer_node_id: peer.clone(),
                        path: s.path,
                        last_frame_ms: s.last_frame_ms,
                    })
                })
                .collect();
            sessions.sort_by(|a, b| {
                (&a.session_id, &a.peer_node_id).cmp(&(&b.session_id, &b.peer_node_id))
            });
            out.entry(node.environment_id.clone())
                .or_default()
                .push(AdminNode {
                    node_id: node_id.clone(),
                    connected_since_ms: node.connected_since_ms,
                    sessions,
                });
        }
        for nodes in out.values_mut() {
            nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        }
        out
    }

    /// Queues for `dest_id` and wakes its writer; `from_conn` fences frames read from a WS connection.
    fn deliver(
        &self,
        frame: &RelayFrame,
        ciphertext_len: usize,
        now_ms: u64,
        from_conn: Option<u64>,
    ) -> Result<Delivery, DeliverError> {
        let wire_len = json_len(frame) + SEQ_FIELD_MAX_BYTES;
        let cost = wire_len + ciphertext_len;
        let queued = Arc::new(frame.clone());
        let mut inner = self.lock();
        if let Some(conn_id) = from_conn
            && !inner.is_current(frame.source_id(), conn_id)
        {
            return Err(DeliverError::Superseded);
        }
        inner.enqueue(frame.dest_id(), queued, wire_len, cost, now_ms)?;
        inner.track_session(frame, now_ms);
        Ok(match inner.nodes.get(frame.dest_id()) {
            Some(node) => {
                node.wake.notify_one();
                Delivery::Live
            }
            None => Delivery::Queued,
        })
    }

    /// Replaces any existing connection for `node_id`; dropping its `LiveNode` cancels it.
    fn register(&self, node_id: &str, environment_id: &str, now_ms: u64) -> Registration {
        let mut inner = self.lock();
        let conn_id = inner.next_conn_id;
        inner.next_conn_id += 1;
        let (cancel, cancelled) = oneshot::channel();
        let wake = Arc::new(Notify::new());
        inner.nodes.insert(
            node_id.to_owned(),
            LiveNode {
                conn_id,
                environment_id: environment_id.to_owned(),
                connected_since_ms: now_ms,
                wake: wake.clone(),
                last_ack: None,
                _cancel: cancel,
            },
        );
        let freed = inner
            .queues
            .get_mut(node_id)
            .map_or(0, |q| q.expire(now_ms));
        inner.queued_bytes -= freed;
        let queued = inner.queues.get(node_id).map_or(0, |q| q.frames.len());
        Registration {
            conn_id,
            wake,
            cancelled,
            queued,
        }
    }

    fn unregister(&self, node_id: &str, conn_id: u64) {
        let mut inner = self.lock();
        if inner.is_current(node_id, conn_id) {
            inner.nodes.remove(node_id);
        }
    }

    /// Teardown of `conn_id` once its outbound channel is dropped: its unacked frames become
    /// unsent again, releasing their in-flight charge, and are resent with the same `seq`.
    fn release(&self, node_id: &str, conn_id: u64) {
        let mut inner = self.lock();
        let HubInner { nodes, queues, .. } = &mut *inner;
        let Some(queue) = queues.get_mut(node_id) else {
            return;
        };
        let mut released = false;
        for queued in queue.frames.iter_mut() {
            if queued.sent_on == Some(conn_id) {
                queued.sent_on = None;
                queued.written = false;
                released = true;
            }
        }
        if released && let Some(node) = nodes.get(node_id) {
            node.wake.notify_one();
        }
    }

    /// Marks `seq` ack-eligible just before `conn_id`'s writer sends it: a fast client can ack
    /// before the send future resolves. [`Self::unmark_written`] rolls back a failed send.
    fn mark_written(&self, node_id: &str, conn_id: u64, seq: u64) {
        self.set_written(node_id, conn_id, seq, true);
    }

    fn unmark_written(&self, node_id: &str, conn_id: u64, seq: u64) {
        self.set_written(node_id, conn_id, seq, false);
    }

    fn set_written(&self, node_id: &str, conn_id: u64, seq: u64, written: bool) {
        let mut inner = self.lock();
        if let Some(queued) = inner
            .queues
            .get_mut(node_id)
            .and_then(|q| q.frames.iter_mut().find(|q| q.seq == seq))
            .filter(|q| q.sent_on == Some(conn_id))
        {
            queued.written = written;
        }
    }

    /// The next unsent frame for the writer of `conn_id` if the in-flight window allows it.
    /// It is pending until [`Self::mark_written`] and stays queued until [`Self::ack`].
    fn next_for(&self, node_id: &str, conn_id: u64, now_ms: u64) -> Next {
        let mut inner = self.lock();
        let HubInner {
            nodes,
            queues,
            queued_bytes,
            ..
        } = &mut *inner;
        if !nodes.get(node_id).is_some_and(|n| n.conn_id == conn_id) {
            return Next::Superseded;
        }
        let Some(queue) = queues.get_mut(node_id) else {
            return Next::Idle;
        };
        *queued_bytes -= queue.expire(now_ms);
        if queue.frames.is_empty() {
            queues.remove(node_id);
            return Next::Idle;
        }
        let mut inflight = 0;
        for queued in &mut queue.frames {
            match queued.sent_on {
                Some(id) if id == conn_id => {
                    inflight += queued.wire_len;
                    continue;
                }
                // A replaced connection's channel may still hold it; resent after that teardown.
                Some(_) => return Next::Idle,
                None => {}
            }
            if inflight > 0 && inflight + queued.wire_len > TUNNEL_INFLIGHT_WINDOW_BYTES {
                return Next::Idle;
            }
            queued.sent_on = Some(conn_id);
            return Next::Frame {
                seq: queued.seq,
                frame: queued.frame.clone(),
            };
        }
        Next::Idle
    }

    /// Cumulative ack from the current connection. `seq` must name a frame written to this
    /// connection (freeing it and every older one) or repeat its previous ack; else `Invalid`.
    fn ack(&self, node_id: &str, conn_id: u64, seq: u64) -> Result<(), AckError> {
        let mut inner = self.lock();
        let HubInner {
            nodes,
            queues,
            queued_bytes,
            ..
        } = &mut *inner;
        let Some(node) = nodes.get_mut(node_id).filter(|n| n.conn_id == conn_id) else {
            return Err(AckError::Superseded);
        };
        let in_flight_here = |queue: &DestQueue| {
            queue
                .frames
                .iter()
                .take_while(|q| q.sent_on == Some(conn_id) && q.written)
                .any(|q| q.seq == seq)
        };
        let Some(queue) = queues.get_mut(node_id).filter(|q| in_flight_here(q)) else {
            return if node.last_ack == Some(seq) {
                Ok(())
            } else {
                Err(AckError::Invalid)
            };
        };
        let mut freed = 0;
        while queue.frames.front().is_some_and(|q| q.seq <= seq) {
            freed += queue.pop_front();
        }
        *queued_bytes -= freed;
        node.last_ack = Some(seq);
        if queue.frames.is_empty() {
            queues.remove(node_id);
        }
        node.wake.notify_one();
        Ok(())
    }
}

/// Format checks plus `source_id == authenticated_node_id`; returns the decoded ciphertext.
pub fn authenticate_frame(
    frame: &RelayFrame,
    authenticated_node_id: &str,
) -> Result<Vec<u8>, ApiError> {
    let ciphertext = frame.validate()?;
    if frame.source_id() != authenticated_node_id {
        return Err(ApiError::SourceMismatch);
    }
    Ok(ciphertext)
}

/// `session_close` (a tiny reason byte) is a control signal: see [`CONTROL_SLOTS_PER_DEST`].
fn is_control(frame: &RelayFrame) -> bool {
    matches!(frame, RelayFrame::Signal(s)
        if s.kind == SignalKind::SessionClose
            && s.ciphertext_b64.len() <= CONTROL_MAX_CIPHERTEXT_BYTES.div_ceil(3) * 4)
}

fn signal_kind_code(kind: SignalKind) -> &'static str {
    match kind {
        SignalKind::IceOffer => "ice_offer",
        SignalKind::IceAnswer => "ice_answer",
        SignalKind::IceCandidate => "ice_candidate",
        SignalKind::DirectUpgraded => "direct_upgraded",
        SignalKind::DirectLost => "direct_lost",
        SignalKind::SessionClose => "session_close",
    }
}

/// The `akort-relay-v2` string binding the full routing envelope of `frame`.
pub fn relay_signing_message(frame: &RelayFrame, ciphertext: &[u8]) -> String {
    let kind = match frame {
        RelayFrame::Data(_) => None,
        RelayFrame::Signal(s) => Some(signal_kind_code(s.kind)),
    };
    crypto::relay_message_v2(
        frame.source_id(),
        frame.dest_id(),
        frame.session_id(),
        kind,
        frame.timestamp_ms(),
        ciphertext,
    )
}

fn forward(
    state: &AppState,
    frame: &RelayFrame,
    ciphertext_len: usize,
    from_conn: Option<u64>,
) -> Result<Delivery, DeliverError> {
    let delivered = state
        .tunnel
        .deliver(frame, ciphertext_len, state.now_ms(), from_conn)?;
    state.metrics.inc(Counter::TunnelFrames);
    state
        .metrics
        .add(Counter::TunnelBytes, ciphertext_len as u64);
    Ok(delivered)
}

/// Holds one of [`MAX_CONNECTIONS`] upgraded-connection slots until dropped.
struct ConnectionSlot(web::Data<AppState>);

impl ConnectionSlot {
    fn acquire(state: &web::Data<AppState>) -> Option<Self> {
        state
            .tunnel
            .try_reserve_connection()
            .then(|| Self(state.clone()))
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.tunnel.release_connection();
    }
}

/// `GET /v1/tunnel` WebSocket upgrade (challenge → hello → welcome → frames); 503 `capacity` when full.
pub async fn ws(
    state: web::Data<AppState>,
    req: HttpRequest,
    body: web::Payload,
) -> Result<HttpResponse, actix_web::Error> {
    let slot = ConnectionSlot::acquire(&state).ok_or(ApiError::Capacity)?;
    let (response, session, stream) = actix_ws::handle(&req, body)?;
    actix_web::rt::spawn(run_connection(slot, session, stream));
    Ok(response)
}

fn close_reason(code: u16) -> Option<CloseReason> {
    Some(CloseCode::Other(code).into())
}

async fn send_frame(
    session: &mut actix_ws::Session,
    frame: &ServerFrame,
) -> Result<(), actix_ws::Closed> {
    let text = serde_json::to_string(frame).map_err(|_| actix_ws::Closed)?;
    session.text(text).await
}

/// One complete inbound message; `Text` holds its ingress permits until dropped.
enum Incoming {
    Text(Bytes, OwnedSemaphorePermit),
    Binary,
    Ping(Bytes),
    Pong,
    Close,
}

/// A fragmented message being reassembled. Text fragments are copied into `buf`, so no actix
/// decoder allocation outlives the read that produced it; binary fragments are only counted.
struct Partial {
    text: bool,
    buf: web::BytesMut,
    len: usize,
    fragments: usize,
    permit: OwnedSemaphorePermit,
}

fn close_with(code: CloseCode) -> End {
    End::Close(Some(code.into()))
}

/// Reassembles fragmented messages itself: actix-ws' aggregation neither caps the fragment count
/// nor lets bytes be charged to [`INGRESS_BUDGET_BYTES`] while they accumulate.
struct MessageReader {
    stream: MessageStream,
    ingress: Arc<Semaphore>,
    partial: Option<Partial>,
}

impl MessageReader {
    fn new(stream: MessageStream, ingress: Arc<Semaphore>) -> Self {
        Self {
            stream: stream.max_frame_size(wire::MAX_JSON_BODY_BYTES),
            ingress,
            partial: None,
        }
    }

    /// Never waits: a reader blocked on budget would keep its decoded frame alive, so an
    /// exhausted budget closes 1013 and the client reconnects with backoff.
    fn charge(&self, len: usize) -> Result<OwnedSemaphorePermit, End> {
        self.ingress
            .clone()
            .try_acquire_many_owned(len as u32)
            .map_err(|_| close_with(CloseCode::Again))
    }

    fn start(&mut self, text: bool, bytes: &[u8]) -> Result<(), End> {
        let mut partial = Partial {
            text,
            buf: web::BytesMut::new(),
            len: 0,
            fragments: 0,
            permit: self.charge(0)?,
        };
        self.push(&mut partial, bytes)?;
        self.partial = Some(partial);
        Ok(())
    }

    fn push(&self, partial: &mut Partial, bytes: &[u8]) -> Result<(), End> {
        partial.fragments += 1;
        if partial.fragments > MAX_MESSAGE_FRAGMENTS {
            return Err(close_with(CloseCode::Size));
        }
        partial.len += bytes.len();
        if partial.len > wire::MAX_JSON_BODY_BYTES {
            return Err(close_with(CloseCode::Protocol));
        }
        if partial.text {
            partial.permit.merge(self.charge(bytes.len())?);
            partial.buf.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn extend(&mut self, bytes: &[u8], last: bool) -> Result<Option<Incoming>, End> {
        let Some(mut partial) = self.partial.take() else {
            return Err(close_with(CloseCode::Protocol));
        };
        self.push(&mut partial, bytes)?;
        if !last {
            self.partial = Some(partial);
            return Ok(None);
        }
        if !partial.text {
            return Ok(Some(Incoming::Binary));
        }
        if std::str::from_utf8(&partial.buf).is_err() {
            return Err(close_with(CloseCode::Protocol));
        }
        Ok(Some(Incoming::Text(partial.buf.freeze(), partial.permit)))
    }

    async fn next(&mut self) -> Result<Incoming, End> {
        loop {
            let message = match self.stream.recv().await {
                Some(Ok(message)) => message,
                Some(Err(_)) => return Err(close_with(CloseCode::Protocol)),
                None => return Err(End::Gone),
            };
            let midway = self.partial.is_some();
            let complete = match message {
                Message::Text(text) if !midway => {
                    let bytes = text.into_bytes();
                    let permit = self.charge(bytes.len())?;
                    Some(Incoming::Text(bytes, permit))
                }
                Message::Binary(_) if !midway => Some(Incoming::Binary),
                Message::Continuation(Item::FirstText(bytes)) if !midway => {
                    self.start(true, &bytes)?;
                    None
                }
                Message::Continuation(Item::FirstBinary(bytes)) if !midway => {
                    self.start(false, &bytes)?;
                    None
                }
                Message::Continuation(Item::Continue(bytes)) => self.extend(&bytes, false)?,
                Message::Continuation(Item::Last(bytes)) => self.extend(&bytes, true)?,
                Message::Ping(bytes) => Some(Incoming::Ping(bytes)),
                Message::Pong(_) => Some(Incoming::Pong),
                Message::Close(_) => Some(Incoming::Close),
                Message::Nop => None,
                Message::Text(_) | Message::Binary(_) | Message::Continuation(_) => {
                    return Err(close_with(CloseCode::Protocol));
                }
            };
            if let Some(incoming) = complete {
                return Ok(incoming);
            }
        }
    }
}

enum HelloOutcome {
    Hello(HelloFrame),
    Rejected,
    /// A transport limit (1002/1009/1013) keeps its own close code during the handshake too.
    Closed(Option<CloseReason>),
    Gone,
}

async fn await_hello(session: &mut actix_ws::Session, reader: &mut MessageReader) -> HelloOutcome {
    loop {
        match reader.next().await {
            Ok(Incoming::Ping(bytes)) => {
                if session.pong(&bytes).await.is_err() {
                    return HelloOutcome::Gone;
                }
            }
            Ok(Incoming::Pong) => {}
            Ok(Incoming::Text(text, _permit)) => {
                return match wire::parse_json::<ClientFrame>(&text) {
                    Ok(ClientFrame::Hello(hello)) => HelloOutcome::Hello(hello),
                    _ => HelloOutcome::Rejected,
                };
            }
            Ok(Incoming::Binary) => return HelloOutcome::Rejected,
            Err(End::Close(reason)) => return HelloOutcome::Closed(reason),
            Ok(Incoming::Close) | Err(End::Gone) => return HelloOutcome::Gone,
        }
    }
}

/// Returns the authenticated `node_id` when the hello signs this connection's challenge.
fn verify_hello(hello: &HelloFrame, challenge_nonce_b64: &str) -> Option<String> {
    if !wire::is_valid_id(&hello.environment_id) {
        return None;
    }
    let key = crypto::decode_public_key(&hello.node_pub_b64).ok()?;
    let msg = crypto::tunnel_hello_message(challenge_nonce_b64, &hello.environment_id);
    crypto::verify_ed25519(&hello.node_pub_b64, msg.as_bytes(), &hello.sig_b64).ok()?;
    Some(crypto::node_id_from_pub(key.as_bytes()))
}

enum Inbound {
    Accepted,
    Superseded,
}

fn handle_inbound(
    state: &AppState,
    node_id: &str,
    conn_id: u64,
    text: &[u8],
) -> Result<Inbound, ApiError> {
    let frame = match wire::parse_json::<ClientFrame>(text)? {
        ClientFrame::Hello(_) => return Err(ApiError::Validation("unexpected_hello")),
        ClientFrame::Data(f) => RelayFrame::Data(f),
        ClientFrame::Signal(f) => RelayFrame::Signal(f),
        ClientFrame::Ack(ack) => {
            return match state.tunnel.ack(node_id, conn_id, ack.seq) {
                Ok(()) => Ok(Inbound::Accepted),
                Err(AckError::Superseded) => Ok(Inbound::Superseded),
                Err(AckError::Invalid) => Err(ApiError::Validation("invalid_ack")),
            };
        }
    };
    let ciphertext = authenticate_frame(&frame, node_id)?;
    match forward(state, &frame, ciphertext.len(), Some(conn_id)) {
        Ok(_) => Ok(Inbound::Accepted),
        Err(DeliverError::Superseded) => Ok(Inbound::Superseded),
        Err(DeliverError::Capacity) => Err(ApiError::Capacity),
    }
}

/// How a connection ends: drop silently, or send a close frame with this reason.
enum End {
    Gone,
    Close(Option<CloseReason>),
}

async fn read_loop(
    state: &AppState,
    node_id: &str,
    conn_id: u64,
    mut session: actix_ws::Session,
    reader: &mut MessageReader,
) -> End {
    let mut violations = 0u32;
    loop {
        let result = match reader.next().await {
            Ok(Incoming::Text(text, _permit)) => handle_inbound(state, node_id, conn_id, &text),
            Ok(Incoming::Binary) => Err(ApiError::Validation("invalid_body")),
            Ok(Incoming::Ping(bytes)) => {
                if session.pong(&bytes).await.is_err() {
                    return End::Gone;
                }
                Ok(Inbound::Accepted)
            }
            Ok(Incoming::Pong) => Ok(Inbound::Accepted),
            Ok(Incoming::Close) => return End::Close(None),
            Err(end) => return end,
        };
        match result {
            Ok(Inbound::Accepted) => {}
            Ok(Inbound::Superseded) => return End::Close(close_reason(CLOSE_REPLACED)),
            Err(err) => {
                let strike = err != ApiError::Capacity;
                let frame = ServerFrame::Error {
                    error: err.code().to_owned(),
                };
                if send_frame(&mut session, &frame).await.is_err() {
                    return End::Gone;
                }
                violations += u32::from(strike);
                if violations >= MAX_VIOLATIONS {
                    return End::Close(close_reason(CLOSE_VIOLATIONS));
                }
            }
        }
    }
}

/// The node's only writer: sends queued frames in order within the in-flight window; the
/// reader's acks free them and wake this loop.
async fn write_loop(
    state: &AppState,
    node_id: &str,
    conn_id: u64,
    wake: &Notify,
    mut session: actix_ws::Session,
) -> End {
    loop {
        match state.tunnel.next_for(node_id, conn_id, state.now_ms()) {
            Next::Superseded => return End::Close(close_reason(CLOSE_REPLACED)),
            Next::Idle => wake.notified().await,
            Next::Frame { seq, frame } => {
                state.tunnel.mark_written(node_id, conn_id, seq);
                if send_frame(&mut session, &ServerFrame::relayed(seq, (*frame).clone()))
                    .await
                    .is_err()
                {
                    state.tunnel.unmark_written(node_id, conn_id, seq);
                    return End::Gone;
                }
            }
        }
    }
}

/// Sends the close frame for at most `timeout`, then frees the slot even if the peer never reads.
async fn finish(
    slot: ConnectionSlot,
    session: actix_ws::Session,
    reason: Option<CloseReason>,
    timeout: Duration,
) {
    let _ = tokio::time::timeout(timeout, session.close(reason)).await;
    drop(slot);
}

async fn run_connection(
    slot: ConnectionSlot,
    mut session: actix_ws::Session,
    stream: actix_ws::MessageStream,
) {
    let state = slot.0.clone();
    let mut reader = MessageReader::new(stream, state.tunnel.ingress.clone());
    let nonce_b64 = crypto::random_nonce_b64();
    let challenge = ServerFrame::Challenge {
        nonce_b64: nonce_b64.clone(),
    };
    if send_frame(&mut session, &challenge).await.is_err() {
        return;
    }
    let hello =
        match tokio::time::timeout(HELLO_TIMEOUT, await_hello(&mut session, &mut reader)).await {
            Ok(HelloOutcome::Hello(hello)) => hello,
            Ok(HelloOutcome::Gone) => return,
            Ok(HelloOutcome::Closed(reason)) => {
                return finish(slot, session, reason, CLOSE_TIMEOUT).await;
            }
            Ok(HelloOutcome::Rejected) | Err(_) => {
                return finish(slot, session, close_reason(CLOSE_BAD_HELLO), CLOSE_TIMEOUT).await;
            }
        };
    let Some(node_id) = verify_hello(&hello, &nonce_b64) else {
        return finish(slot, session, close_reason(CLOSE_BAD_HELLO), CLOSE_TIMEOUT).await;
    };

    let Registration {
        conn_id,
        wake,
        cancelled,
        queued,
    } = state
        .tunnel
        .register(&node_id, &hello.environment_id, state.now_ms());
    state.metrics.connection_opened();
    tracing::debug!(conn_id, queued, "tunnel node connected");

    let welcome = ServerFrame::Welcome {
        node_id: node_id.clone(),
        queued,
        relay_instance_id: state.tunnel.relay_instance_id.clone(),
    };
    let end = if send_frame(&mut session, &welcome).await.is_ok() {
        tokio::select! {
            _ = cancelled => End::Close(close_reason(CLOSE_REPLACED)),
            end = read_loop(&state, &node_id, conn_id, session.clone(), &mut reader) => end,
            end = write_loop(&state, &node_id, conn_id, &wake, session.clone()) => end,
        }
    } else {
        End::Gone
    };

    state.tunnel.unregister(&node_id, conn_id);
    state.metrics.connection_closed();
    tracing::debug!(conn_id, "tunnel node disconnected");
    match end {
        End::Close(reason) => finish(slot, session, reason, CLOSE_TIMEOUT).await,
        End::Gone => drop((slot, session)),
    }
    // Every sender of this socket's outbound channel is gone, so its in-flight frames may resend.
    state.tunnel.release(&node_id, conn_id);
}

fn header<'a>(req: &'a HttpRequest, name: &str) -> Result<&'a str, ApiError> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .ok_or(ApiError::BadSignature)
}

/// `POST /v1/relay` → 202 `RelayResponse`; 503 `capacity` when the queue budget is exhausted.
pub async fn relay_post(
    state: web::Data<AppState>,
    req: HttpRequest,
    body: web::Json<RelayFrame>,
) -> Result<HttpResponse, ApiError> {
    let frame = body.into_inner();
    let node_pub_b64 = header(&req, HEADER_NODE_PUB)?;
    let sig_b64 = header(&req, HEADER_NODE_SIG)?;
    let key = crypto::decode_public_key(node_pub_b64)?;
    let node_id = crypto::node_id_from_pub(key.as_bytes());
    let ciphertext = authenticate_frame(&frame, &node_id)?;
    let msg = relay_signing_message(&frame, &ciphertext);
    crypto::verify_ed25519(node_pub_b64, msg.as_bytes(), sig_b64)?;
    if state.now_ms().abs_diff(frame.timestamp_ms()) > RELAY_SKEW_MS {
        return Err(ApiError::StaleTimestamp);
    }
    let delivered =
        forward(&state, &frame, ciphertext.len(), None).map_err(|_| ApiError::Capacity)?;
    Ok(HttpResponse::Accepted().json(RelayResponse { delivered }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_app;
    use crate::config::Config;
    use crate::testing::{TEST_START_MS, harness};
    use crate::wire::{DataFrame, ErrorBody, SignalFrame};
    use actix_web::http::StatusCode;
    use actix_web::test as atest;
    use ed25519_dalek::{Signer, SigningKey};
    use futures_util::{SinkExt, StreamExt};

    const NODE_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NODE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const NODE_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn data(source: &str, dest: &str, session: &str, ciphertext: &[u8], ts: u64) -> RelayFrame {
        RelayFrame::Data(DataFrame {
            source_id: source.into(),
            dest_id: dest.into(),
            session_id: session.into(),
            byte_len: ciphertext.len() as u64,
            timestamp_ms: ts,
            ciphertext_b64: crypto::b64_encode(ciphertext),
        })
    }

    fn signal(source: &str, dest: &str, session: &str, kind: SignalKind) -> RelayFrame {
        RelayFrame::Signal(SignalFrame {
            source_id: source.into(),
            dest_id: dest.into(),
            session_id: session.into(),
            timestamp_ms: 0,
            kind,
            ciphertext_b64: "AQ".into(),
        })
    }

    fn put(hub: &TunnelHub, frame: &RelayFrame, now_ms: u64) -> Result<Delivery, DeliverError> {
        let len = crypto::b64_decode(frame.ciphertext_b64()).unwrap().len();
        hub.deliver(frame, len, now_ms, None)
    }

    /// Simulates writer plus client: drains every frame for `conn_id` in order, acking each.
    fn drain(hub: &TunnelHub, node: &str, conn_id: u64, now_ms: u64) -> Vec<u64> {
        let mut out = Vec::new();
        while let Next::Frame { seq, frame } = hub.next_for(node, conn_id, now_ms) {
            out.push(frame.timestamp_ms());
            hub.mark_written(node, conn_id, seq);
            hub.ack(node, conn_id, seq).unwrap();
        }
        out
    }

    fn pending_seq(next: Next) -> u64 {
        match next {
            Next::Frame { seq, .. } => seq,
            other => panic!("expected a frame, got {other:?}"),
        }
    }

    /// Simulates the writer: takes the next frame and has the outbound channel accept it.
    fn send(hub: &TunnelHub, node: &str, conn_id: u64, now_ms: u64) -> u64 {
        let seq = pending_seq(hub.next_for(node, conn_id, now_ms));
        hub.mark_written(node, conn_id, seq);
        seq
    }

    /// K3: the client acked before the writer's send future resolved and got `invalid_ack`.
    #[test]
    fn an_ack_racing_the_write_is_accepted_and_a_failed_send_is_rolled_back() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 1), 0).unwrap();
        put(&hub, &data(NODE_A, NODE_B, "s", b"y", 2), 0).unwrap();
        // The writer marks before sending, so an ack arriving mid-send is valid.
        let first = send(&hub, NODE_B, reg.conn_id, 0);
        assert_eq!(hub.ack(NODE_B, reg.conn_id, first), Ok(()));
        // A failed send is rolled back: never acked, and requeued for the next connection.
        let second = send(&hub, NODE_B, reg.conn_id, 0);
        hub.unmark_written(NODE_B, reg.conn_id, second);
        assert_eq!(hub.ack(NODE_B, reg.conn_id, second), Err(AckError::Invalid));
        hub.unregister(NODE_B, reg.conn_id);
        hub.release(NODE_B, reg.conn_id);
        let reg = hub.register(NODE_B, "env", 1);
        assert_eq!(send(&hub, NODE_B, reg.conn_id, 1), second);
        hub.ack(NODE_B, reg.conn_id, second).unwrap();
    }

    #[test]
    fn a_frame_is_not_ack_eligible_until_its_write_is_accepted() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 1), 0).unwrap();
        let seq = pending_seq(hub.next_for(NODE_B, reg.conn_id, 0));
        assert_eq!(
            hub.ack(NODE_B, reg.conn_id, seq),
            Err(AckError::Invalid),
            "the send is still pending in the outbound channel"
        );
        hub.unregister(NODE_B, reg.conn_id);
        hub.release(NODE_B, reg.conn_id);
        let reg = hub.register(NODE_B, "env", 1);
        assert_eq!(reg.queued, 1, "teardown requeued the pending frame");
        assert_eq!(send(&hub, NODE_B, reg.conn_id, 1), seq);
        hub.ack(NODE_B, reg.conn_id, seq).unwrap();
        assert_eq!(hub.lock().queued_bytes, 0);
    }

    fn session_paths(hub: &TunnelHub, env: &str) -> Vec<(String, String, SessionPath)> {
        hub.nodes_by_environment(0)
            .get(env)
            .into_iter()
            .flatten()
            .flat_map(|n| {
                n.sessions.iter().map(|s| {
                    (
                        n.node_id.clone(),
                        format!("{}:{}", s.session_id, s.peer_node_id),
                        s.path,
                    )
                })
            })
            .collect()
    }

    #[test]
    fn unacked_frames_are_resent_with_the_same_seq_on_reconnect() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        for ts in 1..=3 {
            assert_eq!(
                put(&hub, &data(NODE_A, NODE_B, "s", b"x", ts), 0),
                Ok(Delivery::Live)
            );
        }
        let first = send(&hub, NODE_B, reg.conn_id, 0);
        let second = send(&hub, NODE_B, reg.conn_id, 0);
        assert!(second > first);
        hub.ack(NODE_B, reg.conn_id, first).unwrap();
        // Disconnect before acking `second`: nothing is lost, and the resend keeps its seq.
        hub.unregister(NODE_B, reg.conn_id);
        hub.release(NODE_B, reg.conn_id);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 4), 0).unwrap();
        let reg = hub.register(NODE_B, "env", 1);
        assert_eq!(reg.queued, 3);
        assert_eq!(send(&hub, NODE_B, reg.conn_id, 1), second);
        hub.ack(NODE_B, reg.conn_id, second).unwrap();
        assert_eq!(drain(&hub, NODE_B, reg.conn_id, 1), vec![3, 4]);
        assert_eq!(hub.lock().queued_bytes, 0);
        assert!(hub.lock().queues.is_empty());
    }

    #[test]
    fn ack_is_cumulative_and_rejects_unsent_seq() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        for ts in 1..=3 {
            put(&hub, &data(NODE_A, NODE_B, "s", b"x", ts), 0).unwrap();
        }
        let s1 = send(&hub, NODE_B, reg.conn_id, 0);
        let s2 = send(&hub, NODE_B, reg.conn_id, 0);
        assert_eq!(
            hub.ack(NODE_B, reg.conn_id, s2 + 1),
            Err(AckError::Invalid),
            "covers a queued frame never sent"
        );
        assert_eq!(
            hub.ack(NODE_B, reg.conn_id, u64::MAX),
            Err(AckError::Invalid)
        );
        assert_eq!(hub.lock().queues[NODE_B].frames.len(), 3);
        hub.ack(NODE_B, reg.conn_id, s2).unwrap();
        assert_eq!(hub.lock().queues[NODE_B].frames.len(), 1);
        assert_eq!(hub.ack(NODE_B, reg.conn_id, s2), Ok(()), "duplicate ack");
        assert_eq!(
            hub.ack(NODE_B, reg.conn_id, s1),
            Err(AckError::Invalid),
            "stale ack behind the last one"
        );
        assert_eq!(drain(&hub, NODE_B, reg.conn_id, 0), vec![3]);
        assert_eq!(hub.lock().queued_bytes, 0);
    }

    #[test]
    fn window_stops_sending_beyond_inflight_budget_until_ack() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        let big = vec![7u8; 700 * 1024];
        for ts in 1..=4 {
            put(&hub, &data(NODE_A, NODE_B, "s", &big, ts), 0).unwrap();
        }
        let wire_len = hub.lock().queues[NODE_B].frames[0].wire_len;
        let per_window = TUNNEL_INFLIGHT_WINDOW_BYTES / wire_len;
        assert_eq!(per_window, 2, "test assumes two frames fit one window");
        let s1 = send(&hub, NODE_B, reg.conn_id, 0);
        send(&hub, NODE_B, reg.conn_id, 0);
        assert_eq!(hub.next_for(NODE_B, reg.conn_id, 0), Next::Idle);
        hub.ack(NODE_B, reg.conn_id, s1).unwrap();
        let s3 = send(&hub, NODE_B, reg.conn_id, 0);
        assert_eq!(hub.next_for(NODE_B, reg.conn_id, 0), Next::Idle);
        assert_eq!(
            hub.lock().queues[NODE_B].frames.len(),
            3,
            "in-flight frames stay queued"
        );
        hub.ack(NODE_B, reg.conn_id, s3).unwrap();
        send(&hub, NODE_B, reg.conn_id, 0);

        let huge = vec![7u8; wire::MAX_FRAME_CIPHERTEXT_BYTES];
        let reg_c = hub.register(NODE_C, "env", 0);
        for ts in 1..=2 {
            put(&hub, &data(NODE_A, NODE_C, "s", &huge, ts), 0).unwrap();
        }
        send(&hub, NODE_C, reg_c.conn_id, 0);
        assert_eq!(
            hub.next_for(NODE_C, reg_c.conn_id, 0),
            Next::Idle,
            "one max frame always flies, a second exceeds the window"
        );
    }

    #[test]
    fn queue_drops_oldest_beyond_capacity_and_expired() {
        let hub = TunnelHub::new();
        for i in 0..(QUEUE_CAPACITY as u64 + 5) {
            put(&hub, &data(NODE_A, NODE_B, "s", b"x", i), 0).unwrap();
        }
        let reg = hub.register(NODE_B, "env", QUEUE_TTL_MS);
        assert_eq!(reg.queued, QUEUE_CAPACITY);
        let got = drain(&hub, NODE_B, reg.conn_id, QUEUE_TTL_MS);
        assert_eq!(got, (5..QUEUE_CAPACITY as u64 + 5).collect::<Vec<_>>());

        put(&hub, &data(NODE_A, NODE_C, "s", b"old", 0), 0).unwrap();
        put(&hub, &data(NODE_A, NODE_C, "s", b"new", 1), 1_000).unwrap();
        let reg = hub.register(NODE_C, "env", QUEUE_TTL_MS + 1);
        assert_eq!(reg.queued, 1);
        assert_eq!(drain(&hub, NODE_C, reg.conn_id, QUEUE_TTL_MS + 1), vec![1]);
        assert_eq!(hub.lock().queued_bytes, 0);
    }

    #[test]
    fn handoff_loses_no_frame_and_cancels_old_connection() {
        let hub = TunnelHub::new();
        let mut old = hub.register(NODE_B, "env", 0);
        for ts in 1..=2 {
            put(&hub, &data(NODE_A, NODE_B, "s", b"x", ts), 0).unwrap();
        }
        let seq = send(&hub, NODE_B, old.conn_id, 0);
        assert!(old.cancelled.try_recv().is_err());
        let new = hub.register(NODE_B, "env", 1);
        assert!(matches!(
            old.cancelled.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert_eq!(new.queued, 2);
        assert_eq!(hub.ack(NODE_B, old.conn_id, seq), Err(AckError::Superseded));
        assert_eq!(hub.next_for(NODE_B, old.conn_id, 1), Next::Superseded);
        hub.unregister(NODE_B, old.conn_id);
        assert_eq!(hub.connected_nodes(), 1);
        assert_eq!(
            hub.next_for(NODE_B, new.conn_id, 1),
            Next::Idle,
            "the old channel may still hold the in-flight frame until teardown"
        );
        hub.release(NODE_B, old.conn_id);
        assert_eq!(drain(&hub, NODE_B, new.conn_id, 1), vec![1, 2]);
    }

    #[test]
    fn superseded_connection_inbound_frame_is_ignored() {
        let hub = TunnelHub::new();
        let old = hub.register(NODE_A, "env", 0);
        let new = hub.register(NODE_A, "env", 0);
        let frame = data(NODE_A, NODE_B, "s", b"x", 1);
        assert_eq!(
            hub.deliver(&frame, 1, 0, Some(old.conn_id)),
            Err(DeliverError::Superseded)
        );
        assert!(hub.lock().queues.is_empty());
        assert!(hub.lock().sessions.is_empty());
        assert_eq!(
            hub.deliver(&frame, 1, 0, Some(new.conn_id)),
            Ok(Delivery::Queued)
        );
    }

    #[test]
    fn queue_byte_budget_is_enforced() {
        let hub = TunnelHub::new();
        let big = vec![7u8; wire::MAX_FRAME_CIPHERTEXT_BYTES];
        let frame = |dest: &str, ts| data(NODE_A, dest, "s", &big, ts);
        let cost = serde_json::to_string(&frame(NODE_B, 0)).unwrap().len()
            + SEQ_FIELD_MAX_BYTES
            + big.len();
        let per_dest = MAX_QUEUE_BYTES_PER_DEST / cost;
        for ts in 0..=per_dest as u64 {
            put(&hub, &frame(NODE_B, ts), 0).unwrap();
        }
        assert_eq!(hub.lock().queues[NODE_B].frames.len(), per_dest);
        assert!(hub.lock().queues[NODE_B].bytes <= MAX_QUEUE_BYTES_PER_DEST);

        let mut dest = 0u64;
        let outcome = loop {
            dest += 1;
            let id = format!("{dest:064x}");
            match put(&hub, &frame(&id, 0), 0) {
                Ok(_) => {}
                Err(err) => break err,
            }
        };
        assert_eq!(outcome, DeliverError::Capacity);
        let inner = hub.lock();
        assert!(inner.queued_bytes <= MAX_QUEUE_BYTES_TOTAL);
        assert!(inner.queued_bytes + cost > MAX_QUEUE_BYTES_TOTAL);
        assert_eq!(
            inner.queued_bytes,
            inner.queues.values().map(|q| q.bytes).sum::<usize>()
        );
        drop(inner);
        assert_eq!(
            put(&hub, &frame(NODE_C, 1), QUEUE_TTL_MS + 1),
            Ok(Delivery::Queued)
        );
        assert_eq!(hub.lock().queued_bytes, cost);
    }

    #[test]
    fn queue_destinations_are_bounded() {
        let hub = TunnelHub::new();
        for i in 0..MAX_QUEUE_DESTINATIONS {
            put(&hub, &data(NODE_A, &format!("{i:064x}"), "s", b"z", 0), 0).unwrap();
        }
        let extra = data(NODE_A, NODE_B, "s", b"z", 0);
        assert_eq!(put(&hub, &extra, 0), Err(DeliverError::Capacity));
        assert_eq!(put(&hub, &extra, QUEUE_TTL_MS + 1), Ok(Delivery::Queued));
        assert_eq!(hub.lock().queues.len(), 1);
    }

    #[test]
    fn eviction_and_ttl_never_drop_in_flight_frames_until_ack_or_teardown() {
        let hub = TunnelHub::new();
        let reg_b = hub.register(NODE_B, "env", 0);
        let reg_c = hub.register(NODE_C, "env", 0);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 0), 0).unwrap();
        put(&hub, &data(NODE_A, NODE_C, "s", b"y", 0), 0).unwrap();
        let seq_b = send(&hub, NODE_B, reg_b.conn_id, 0);
        let seq_c = send(&hub, NODE_C, reg_c.conn_id, 0);
        let charge = hub.lock().queued_bytes / 2;

        for ts in 1..=(QUEUE_CAPACITY as u64 + 3) {
            put(&hub, &data(NODE_A, NODE_B, "s", b"x", ts), 0).unwrap();
        }
        {
            let inner = hub.lock();
            let queue = &inner.queues[NODE_B];
            assert_eq!(queue.frames.len(), QUEUE_CAPACITY);
            assert_eq!(
                queue.frames[0].seq, seq_b,
                "the in-flight frame survives eviction"
            );
            assert_eq!(
                queue.frames[1].frame.timestamp_ms(),
                5,
                "the oldest unsent frames went instead"
            );
        }

        let late = QUEUE_TTL_MS + 1;
        assert_eq!(hub.next_for(NODE_B, reg_b.conn_id, late), Next::Idle);
        assert_eq!(hub.next_for(NODE_C, reg_c.conn_id, late), Next::Idle);
        assert_eq!(
            hub.lock().queued_bytes,
            2 * charge,
            "expired unsent frames are freed, in-flight ones stay charged"
        );

        hub.ack(NODE_B, reg_b.conn_id, seq_b).unwrap();
        assert_eq!(hub.lock().queued_bytes, charge, "the ack frees it");
        hub.unregister(NODE_C, reg_c.conn_id);
        let reg_c2 = hub.register(NODE_C, "env", late);
        assert_eq!(reg_c2.queued, 1, "still charged after unregister");
        assert_eq!(hub.next_for(NODE_C, reg_c2.conn_id, late), Next::Idle);
        hub.release(NODE_C, reg_c.conn_id);
        assert_eq!(
            hub.next_for(NODE_C, reg_c2.conn_id, late),
            Next::Idle,
            "after teardown it is unsent again, so TTL may finally drop it"
        );
        assert_eq!(hub.lock().queued_bytes, 0);
        assert_eq!(
            hub.ack(NODE_C, reg_c2.conn_id, seq_c),
            Err(AckError::Invalid)
        );
    }

    #[test]
    fn destination_full_of_in_flight_frames_rejects_new_frames() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        for ts in 0..QUEUE_CAPACITY as u64 {
            put(&hub, &data(NODE_A, NODE_B, "s", b"x", ts), 0).unwrap();
        }
        let first = send(&hub, NODE_B, reg.conn_id, 0);
        for _ in 1..QUEUE_CAPACITY {
            send(&hub, NODE_B, reg.conn_id, 0);
        }
        let extra = data(NODE_A, NODE_B, "s", b"x", 99);
        assert_eq!(put(&hub, &extra, 0), Err(DeliverError::Capacity));
        assert_eq!(
            put(&hub, &extra, QUEUE_TTL_MS + 1),
            Err(DeliverError::Capacity),
            "TTL never frees in-flight frames"
        );
        assert_eq!(hub.lock().queues[NODE_B].frames.len(), QUEUE_CAPACITY);
        hub.ack(NODE_B, reg.conn_id, first).unwrap();
        assert_eq!(put(&hub, &extra, 0), Ok(Delivery::Live));
    }

    #[test]
    fn ack_for_a_seq_sent_to_another_destination_is_invalid() {
        let hub = TunnelHub::new();
        let reg_b = hub.register(NODE_B, "env", 0);
        let reg_c = hub.register(NODE_C, "env", 0);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 1), 0).unwrap();
        put(&hub, &data(NODE_A, NODE_C, "s", b"x", 2), 0).unwrap();
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 3), 0).unwrap();
        let b1 = send(&hub, NODE_B, reg_b.conn_id, 0);
        let c1 = send(&hub, NODE_C, reg_c.conn_id, 0);
        let b2 = send(&hub, NODE_B, reg_b.conn_id, 0);
        assert!(b1 < c1 && c1 < b2);
        assert_eq!(hub.ack(NODE_B, reg_b.conn_id, c1), Err(AckError::Invalid));
        assert_eq!(hub.lock().queues[NODE_B].frames.len(), 2, "nothing freed");
        assert_eq!(hub.ack(NODE_C, reg_c.conn_id, b1), Err(AckError::Invalid));
        hub.ack(NODE_B, reg_b.conn_id, b2).unwrap();
        hub.ack(NODE_C, reg_c.conn_id, c1).unwrap();
        assert_eq!(hub.lock().queued_bytes, 0);
    }

    #[test]
    fn relay_instance_id_is_random_per_hub() {
        let (a, b) = (TunnelHub::new(), TunnelHub::new());
        assert_eq!(crypto::b64_decode(a.relay_instance_id()).unwrap().len(), 16);
        assert_eq!(a.relay_instance_id(), a.relay_instance_id());
        assert_ne!(a.relay_instance_id(), b.relay_instance_id());
    }

    #[test]
    fn connection_slots_are_capped() {
        let hub = TunnelHub::new();
        for _ in 0..MAX_CONNECTIONS {
            assert!(hub.try_reserve_connection());
        }
        assert!(!hub.try_reserve_connection());
        hub.release_connection();
        assert!(hub.try_reserve_connection());
    }

    #[test]
    fn sessions_are_pair_scoped_indexed_and_expire() {
        let hub = TunnelHub::new();
        let _a = hub.register(NODE_A, "env", 0);
        let _b = hub.register(NODE_B, "env", 0);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 0), 5).unwrap();
        put(
            &hub,
            &signal(NODE_B, NODE_A, "s", SignalKind::DirectUpgraded),
            6,
        )
        .unwrap();
        put(
            &hub,
            &signal(NODE_C, NODE_A, "s", SignalKind::DirectLost),
            7,
        )
        .unwrap();
        let ab = format!("s:{NODE_B}");
        let ac = format!("s:{NODE_C}");
        let ba = format!("s:{NODE_A}");
        assert_eq!(
            session_paths(&hub, "env"),
            vec![
                (NODE_A.to_owned(), ab.clone(), SessionPath::Direct),
                (NODE_A.to_owned(), ac, SessionPath::Relay),
                (NODE_B.to_owned(), ba.clone(), SessionPath::Direct),
            ]
        );
        let later = 7 + SESSION_IDLE_TTL_MS + 1;
        put(
            &hub,
            &data(NODE_A, NODE_B, "s", b"x", 0),
            SESSION_SWEEP_INTERVAL_MS,
        )
        .unwrap();
        put(&hub, &data(NODE_A, NODE_B, "t", b"x", 0), later).unwrap();
        let inner = hub.lock();
        assert_eq!(inner.sessions.len(), 2);
        assert!(!inner.sessions_by_node.contains_key(NODE_C));
        assert_eq!(inner.sessions_by_node[NODE_A].len(), 2);
    }

    #[test]
    fn expired_sessions_are_hidden_at_read_time_without_new_frames() {
        let hub = TunnelHub::new();
        let _a = hub.register(NODE_A, "env", 0);
        put(&hub, &data(NODE_A, NODE_B, "s", b"x", 0), 0).unwrap();
        let sessions = |now| {
            hub.nodes_by_environment(now)["env"][0]
                .sessions
                .iter()
                .map(|s| s.session_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(sessions(SESSION_IDLE_TTL_MS), vec!["s".to_owned()]);
        assert!(sessions(SESSION_IDLE_TTL_MS + 1).is_empty());
        assert_eq!(hub.lock().sessions.len(), 1, "reads never sweep");
    }

    #[test]
    fn session_sweeps_are_rate_limited_even_at_capacity() {
        let hub = TunnelHub::new();
        {
            let mut inner = hub.lock();
            inner.last_session_sweep_ms = 1;
            for i in 0..MAX_TRACKED_SESSIONS {
                inner.sessions.insert(
                    (format!("s{i}"), NODE_A.into(), NODE_B.into()),
                    SessionState {
                        path: SessionPath::Relay,
                        last_frame_ms: 0,
                    },
                );
            }
        }
        let now = SESSION_IDLE_TTL_MS + 2;
        put(&hub, &data(NODE_A, NODE_C, "new", b"x", 0), now).unwrap();
        assert_eq!(hub.lock().last_session_sweep_ms, now);
        assert_eq!(hub.lock().sessions.len(), 1, "the due sweep ran once");
        let mut inner = hub.lock();
        inner.last_session_sweep_ms = now;
        for i in 0..MAX_TRACKED_SESSIONS {
            inner.sessions.insert(
                (format!("e{i}"), NODE_A.into(), NODE_B.into()),
                SessionState {
                    path: SessionPath::Relay,
                    last_frame_ms: 0,
                },
            );
        }
        drop(inner);
        put(&hub, &data(NODE_A, NODE_C, "later", b"x", 0), now + 1).unwrap();
        let inner = hub.lock();
        assert_eq!(
            inner.last_session_sweep_ms, now,
            "no sweep per insert at capacity"
        );
        assert!(
            !inner
                .sessions
                .contains_key(&("later".into(), NODE_A.into(), NODE_C.into()))
        );
    }

    #[test]
    fn sessions_per_node_are_bounded() {
        let hub = TunnelHub::new();
        for i in 0..=MAX_SESSIONS_PER_NODE {
            put(&hub, &data(NODE_A, NODE_B, &format!("s{i}"), b"x", 0), 0).unwrap();
        }
        let inner = hub.lock();
        assert_eq!(inner.sessions.len(), MAX_SESSIONS_PER_NODE);
        assert_eq!(inner.sessions_by_node[NODE_B].len(), MAX_SESSIONS_PER_NODE);
    }

    #[test]
    fn signal_kind_codes_match_wire_serialization() {
        for kind in [
            SignalKind::IceOffer,
            SignalKind::IceAnswer,
            SignalKind::IceCandidate,
            SignalKind::DirectUpgraded,
            SignalKind::DirectLost,
        ] {
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::json!(signal_kind_code(kind))
            );
        }
    }

    #[test]
    fn authenticate_frame_rejects_violations() {
        let ok = data(NODE_A, NODE_B, "s", b"hi", 0);
        assert_eq!(authenticate_frame(&ok, NODE_A).unwrap(), b"hi");
        assert_eq!(
            authenticate_frame(&ok, NODE_B).unwrap_err(),
            ApiError::SourceMismatch
        );
        let mut bad_len = ok.clone();
        if let RelayFrame::Data(f) = &mut bad_len {
            f.byte_len = 9;
        }
        assert_eq!(
            authenticate_frame(&bad_len, NODE_A).unwrap_err().code(),
            "byte_len_mismatch"
        );
        let big = data(
            NODE_A,
            NODE_B,
            "s",
            &vec![0; wire::MAX_FRAME_CIPHERTEXT_BYTES + 1],
            0,
        );
        assert_eq!(
            authenticate_frame(&big, NODE_A).unwrap_err().code(),
            "ciphertext_too_large"
        );
        let mut empty = ok;
        if let RelayFrame::Data(f) = &mut empty {
            f.byte_len = 0;
            f.ciphertext_b64 = String::new();
        }
        assert_eq!(
            authenticate_frame(&empty, NODE_A).unwrap_err().code(),
            "invalid_ciphertext"
        );
    }

    fn signing_key(seed: u8) -> (SigningKey, String, String) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let pub_b64 = crypto::b64_encode(sk.verifying_key().as_bytes());
        let node_id = crypto::node_id_from_pub(sk.verifying_key().as_bytes());
        (sk, pub_b64, node_id)
    }

    fn sign_relay(sk: &SigningKey, frame: &RelayFrame) -> String {
        let ciphertext = crypto::b64_decode(frame.ciphertext_b64()).unwrap();
        let msg = relay_signing_message(frame, &ciphertext);
        crypto::b64_encode(&sk.sign(msg.as_bytes()).to_bytes())
    }

    macro_rules! post_relay {
        ($app:expr, $frame:expr, $pub_b64:expr, $sig_b64:expr) => {{
            let req = atest::TestRequest::post()
                .uri("/v1/relay")
                .insert_header((HEADER_NODE_PUB, $pub_b64))
                .insert_header((HEADER_NODE_SIG, $sig_b64))
                .set_json($frame)
                .to_request();
            let resp = atest::call_service($app, req).await;
            let status = resp.status();
            let body: serde_json::Value = atest::read_body_json(resp).await;
            (status, body)
        }};
    }

    #[actix_web::test]
    async fn relay_post_checks_v2_signature_source_and_skew() {
        let h = harness(Config::default());
        let app = atest::init_service(build_app(h.state.clone())).await;
        let (sk, pub_b64, node_id) = signing_key(3);

        let frame = data(&node_id, NODE_B, "s", b"cipher", TEST_START_MS);
        let sig = sign_relay(&sk, &frame);
        let (status, body) = post_relay!(&app, &frame, pub_b64.as_str(), sig.as_str());
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, serde_json::json!({ "delivered": "queued" }));
        assert_eq!(h.state.metrics.get(Counter::TunnelFrames), 1);
        assert_eq!(h.state.metrics.get(Counter::TunnelBytes), 6);

        let other = data(&node_id, NODE_B, "s", b"cipher!", TEST_START_MS);
        let (_, body) = post_relay!(&app, &other, pub_b64.as_str(), sig.as_str());
        assert_eq!(body["error"], "bad_signature");

        let redirected = data(&node_id, NODE_C, "s", b"cipher", TEST_START_MS);
        let (status, body) = post_relay!(&app, &redirected, pub_b64.as_str(), sig.as_str());
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "bad_signature");

        let mut offer = signal(&node_id, NODE_B, "s", SignalKind::IceOffer);
        if let RelayFrame::Signal(s) = &mut offer {
            s.timestamp_ms = TEST_START_MS;
        }
        let offer_sig = sign_relay(&sk, &offer);
        let mut lost = offer.clone();
        if let RelayFrame::Signal(s) = &mut lost {
            s.kind = SignalKind::DirectLost;
        }
        let (_, body) = post_relay!(&app, &lost, pub_b64.as_str(), offer_sig.as_str());
        assert_eq!(body["error"], "bad_signature");
        let (status, _) = post_relay!(&app, &offer, pub_b64.as_str(), offer_sig.as_str());
        assert_eq!(status, StatusCode::ACCEPTED);

        let spoofed = data(NODE_A, NODE_B, "s", b"cipher", TEST_START_MS);
        let spoofed_sig = sign_relay(&sk, &spoofed);
        let (_, body) = post_relay!(&app, &spoofed, pub_b64.as_str(), spoofed_sig.as_str());
        assert_eq!(body["error"], "source_mismatch");

        let stale = data(
            &node_id,
            NODE_B,
            "s",
            b"c",
            TEST_START_MS - RELAY_SKEW_MS - 1,
        );
        let stale_sig = sign_relay(&sk, &stale);
        let (_, body) = post_relay!(&app, &stale, pub_b64.as_str(), stale_sig.as_str());
        assert_eq!(body["error"], "stale_timestamp");
        let edge = data(&node_id, NODE_B, "s", b"c", TEST_START_MS + RELAY_SKEW_MS);
        let edge_sig = sign_relay(&sk, &edge);
        let (status, _) = post_relay!(&app, &edge, pub_b64.as_str(), edge_sig.as_str());
        assert_eq!(status, StatusCode::ACCEPTED);

        let req = atest::TestRequest::post()
            .uri("/v1/relay")
            .set_json(&frame)
            .to_request();
        let resp = atest::call_service(&app, req).await;
        let body: ErrorBody = atest::read_body_json(resp).await;
        assert_eq!(body.error, "bad_signature");
    }

    #[actix_web::test]
    async fn relay_post_rejects_capacity_when_budget_exhausted() {
        let h = harness(Config::default());
        let app = atest::init_service(build_app(h.state.clone())).await;
        let (sk, pub_b64, node_id) = signing_key(4);
        for i in 0..MAX_QUEUE_DESTINATIONS {
            let dest = format!("{i:064x}");
            put(
                &h.state.tunnel,
                &data(NODE_A, &dest, "s", b"z", 0),
                TEST_START_MS,
            )
            .unwrap();
        }
        let frame = data(&node_id, NODE_B, "s", b"cipher", TEST_START_MS);
        let sig = sign_relay(&sk, &frame);
        let (status, body) = post_relay!(&app, &frame, pub_b64.as_str(), sig.as_str());
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"], "capacity");
        assert_eq!(h.state.metrics.get(Counter::TunnelFrames), 0);
    }

    fn upgrade_request() -> atest::TestRequest {
        atest::TestRequest::get()
            .uri("/v1/tunnel")
            .insert_header(("upgrade", "websocket"))
            .insert_header(("connection", "upgrade"))
            .insert_header(("sec-websocket-version", "13"))
            .insert_header(("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="))
    }

    #[actix_web::test]
    async fn ws_upgrade_rejected_503_when_connections_full() {
        let h = harness(Config::default());
        let app = atest::init_service(build_app(h.state.clone())).await;
        for _ in 0..MAX_CONNECTIONS {
            assert!(h.state.tunnel.try_reserve_connection());
        }
        let resp = atest::call_service(&app, upgrade_request().to_request()).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: ErrorBody = atest::read_body_json(resp).await;
        assert_eq!(body.error, "capacity");
        h.state.tunnel.release_connection();
        let resp = atest::call_service(&app, upgrade_request().to_request()).await;
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
    }

    #[actix_web::test]
    async fn close_timeout_releases_slot_for_never_reading_client() {
        let h = harness(Config::default());
        let slot = ConnectionSlot::acquire(&h.state).unwrap();
        let (req, mut payload) = upgrade_request().to_http_parts();
        let body = <web::Payload as actix_web::FromRequest>::from_request(&req, &mut payload)
            .await
            .unwrap();
        // The response body (the outbound channel's only reader) is held but never polled.
        let (_response, mut session, _stream) = actix_ws::handle(&req, body).unwrap();
        let mut admitted = 0;
        while tokio::time::timeout(Duration::from_millis(20), session.text("x"))
            .await
            .is_ok()
        {
            admitted += 1;
        }
        assert_eq!(admitted, 32, "the outbound channel is full");
        assert_eq!(h.state.tunnel.connections.load(Ordering::Acquire), 1);
        let released = tokio::time::timeout(
            Duration::from_secs(5),
            finish(
                slot,
                session,
                close_reason(CLOSE_REPLACED),
                Duration::from_millis(50),
            ),
        )
        .await;
        assert!(released.is_ok(), "close must not hold the slot");
        assert_eq!(h.state.tunnel.connections.load(Ordering::Acquire), 0);
    }

    async fn next_frame<C: WsConn>(conn: &mut C) -> serde_json::Value {
        loop {
            match conn.next().await.unwrap().unwrap() {
                awc::ws::Frame::Text(bytes) => return serde_json::from_slice(&bytes).unwrap(),
                awc::ws::Frame::Ping(_) | awc::ws::Frame::Pong(_) => {}
                other => panic!("unexpected frame {other:?}"),
            }
        }
    }

    async fn next_close<C: WsConn>(conn: &mut C) -> Option<u16> {
        loop {
            match conn.next().await? {
                Ok(awc::ws::Frame::Close(reason)) => return reason.map(|r| u16::from(r.code)),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    async fn send_json<C: WsConn>(conn: &mut C, value: serde_json::Value) {
        conn.send(awc::ws::Message::Text(value.to_string().into()))
            .await
            .unwrap();
    }

    trait WsConn:
        futures_util::Stream<Item = Result<awc::ws::Frame, awc::error::WsProtocolError>>
        + futures_util::Sink<awc::ws::Message, Error = awc::error::WsProtocolError>
        + Unpin
    {
    }
    impl<T> WsConn for T where
        T: futures_util::Stream<Item = Result<awc::ws::Frame, awc::error::WsProtocolError>>
            + futures_util::Sink<awc::ws::Message, Error = awc::error::WsProtocolError>
            + Unpin
    {
    }

    async fn connect(
        srv: &mut actix_test::TestServer,
        sk: &SigningKey,
        env: &str,
    ) -> impl WsConn + use<> {
        let mut conn = srv.ws_at("/v1/tunnel").await.unwrap();
        let challenge = next_frame(&mut conn).await;
        assert_eq!(challenge["type"], "challenge");
        let nonce = challenge["nonce_b64"].as_str().unwrap();
        let msg = crypto::tunnel_hello_message(nonce, env);
        send_json(
            &mut conn,
            serde_json::json!({
                "type": "hello",
                "node_pub_b64": crypto::b64_encode(sk.verifying_key().as_bytes()),
                "environment_id": env,
                "sig_b64": crypto::b64_encode(&sk.sign(msg.as_bytes()).to_bytes()),
            }),
        )
        .await;
        conn
    }

    #[actix_web::test]
    async fn ws_handshake_relays_frames_and_enforces_violations() {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (sk_a, _, id_a) = signing_key(1);
        let (sk_b, _, id_b) = signing_key(2);

        put(
            &h.state.tunnel,
            &data(&id_a, &id_b, "s", b"early", 0),
            TEST_START_MS,
        )
        .unwrap();

        let mut a = connect(&mut srv, &sk_a, "env").await;
        let welcome = next_frame(&mut a).await;
        assert_eq!(
            welcome,
            serde_json::json!({
                "type": "welcome",
                "node_id": id_a,
                "queued": 0,
                "relay_instance_id": h.state.tunnel.relay_instance_id(),
            })
        );
        let mut b = connect(&mut srv, &sk_b, "env").await;
        assert_eq!(next_frame(&mut b).await["queued"], 1);
        assert_eq!(
            next_frame(&mut b).await["ciphertext_b64"],
            crypto::b64_encode(b"early")
        );

        let frame = serde_json::to_value(data(&id_a, &id_b, "s", b"hello", 7)).unwrap();
        send_json(&mut a, frame.clone()).await;
        let mut got = next_frame(&mut b).await;
        let seq = got.as_object_mut().unwrap().remove("seq").unwrap();
        assert_eq!(got, frame, "only `seq` is added");
        send_json(&mut b, serde_json::json!({ "type": "ack", "seq": seq })).await;
        send_json(
            &mut b,
            serde_json::json!({ "type": "ack", "seq": u64::MAX }),
        )
        .await;
        assert_eq!(
            next_frame(&mut b).await,
            serde_json::json!({ "type": "error", "error": "invalid_ack" })
        );

        let spoofed = serde_json::to_value(data(&id_b, &id_a, "s", b"x", 7)).unwrap();
        for _ in 0..MAX_VIOLATIONS {
            send_json(&mut a, spoofed.clone()).await;
            assert_eq!(
                next_frame(&mut a).await,
                serde_json::json!({ "type": "error", "error": "source_mismatch" })
            );
        }
        assert_eq!(next_close(&mut a).await, Some(CLOSE_VIOLATIONS));

        let mut b2 = connect(&mut srv, &sk_b, "env").await;
        assert_eq!(next_frame(&mut b2).await["type"], "welcome");
        assert_eq!(next_close(&mut b).await, Some(CLOSE_REPLACED));
        assert_eq!(h.state.tunnel.connected_nodes(), 1);
        put(
            &h.state.tunnel,
            &data(&id_a, &id_b, "s", b"after", 8),
            TEST_START_MS,
        )
        .unwrap();
        assert_eq!(
            next_frame(&mut b2).await["ciphertext_b64"],
            crypto::b64_encode(b"after")
        );
    }

    #[actix_web::test]
    async fn ws_oversized_message_is_protocol_error_but_oversized_ciphertext_is_a_strike() {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (sk, _, id) = signing_key(5);

        let mut conn = connect(&mut srv, &sk, "env").await;
        assert_eq!(next_frame(&mut conn).await["type"], "welcome");
        let big = vec![1u8; wire::MAX_FRAME_CIPHERTEXT_BYTES + 1];
        let parseable = serde_json::to_value(data(&id, NODE_B, "s", &big, 0)).unwrap();
        assert!(parseable.to_string().len() <= wire::MAX_JSON_BODY_BYTES);
        send_json(&mut conn, parseable).await;
        assert_eq!(
            next_frame(&mut conn).await,
            serde_json::json!({ "type": "error", "error": "ciphertext_too_large" })
        );
        let oversized = "x".repeat(wire::MAX_JSON_BODY_BYTES + 1);
        conn.send(awc::ws::Message::Text(oversized.into()))
            .await
            .unwrap();
        assert_eq!(next_close(&mut conn).await, Some(1002));

        let mut conn = connect(&mut srv, &sk, "env").await;
        assert_eq!(next_frame(&mut conn).await["type"], "welcome");
        let chunk = actix_web::web::Bytes::from(vec![b'x'; wire::MAX_JSON_BODY_BYTES / 2 + 1]);
        for item in [
            actix_ws::Item::FirstText(chunk.clone()),
            actix_ws::Item::Last(chunk),
        ] {
            conn.send(awc::ws::Message::Continuation(item))
                .await
                .unwrap();
        }
        assert_eq!(next_close(&mut conn).await, Some(1002));
    }

    #[actix_web::test]
    async fn ws_message_without_ingress_budget_closes_1013_without_relaying() {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (sk_a, _, id_a) = signing_key(1);
        let (sk_b, _, id_b) = signing_key(2);
        let mut a = connect(&mut srv, &sk_a, "env").await;
        assert_eq!(next_frame(&mut a).await["type"], "welcome");
        let mut b = connect(&mut srv, &sk_b, "env").await;
        assert_eq!(next_frame(&mut b).await["type"], "welcome");

        let ingress = h.state.tunnel.ingress.clone();
        let held = ingress
            .clone()
            .try_acquire_many_owned(INGRESS_BUDGET_BYTES as u32)
            .unwrap();
        let frame = serde_json::to_value(data(&id_a, &id_b, "s", b"nope", 1)).unwrap();
        send_json(&mut a, frame).await;
        let closed = tokio::time::timeout(Duration::from_secs(5), next_close(&mut a)).await;
        assert_eq!(closed, Ok(Some(1013)), "no waiting while holding the frame");
        assert!(h.state.tunnel.lock().queues.is_empty(), "nothing relayed");

        let mut c = srv.ws_at("/v1/tunnel").await.unwrap();
        assert_eq!(next_frame(&mut c).await["type"], "challenge");
        send_json(&mut c, serde_json::json!({ "type": "hello" })).await;
        let closed = tokio::time::timeout(Duration::from_secs(5), next_close(&mut c)).await;
        assert_eq!(
            closed,
            Ok(Some(1013)),
            "the hello keeps the transport close code"
        );
        drop(held);
        assert_eq!(ingress.available_permits(), INGRESS_BUDGET_BYTES);
    }

    #[actix_web::test]
    async fn ws_fragment_without_ingress_budget_closes_1013_and_returns_permits() {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (sk, _, _) = signing_key(1);
        let mut conn = connect(&mut srv, &sk, "env").await;
        assert_eq!(next_frame(&mut conn).await["type"], "welcome");

        let chunk = actix_web::web::Bytes::from_static(b"{\"type\":");
        let ingress = h.state.tunnel.ingress.clone();
        let _held = ingress
            .clone()
            .try_acquire_many_owned((INGRESS_BUDGET_BYTES - chunk.len()) as u32)
            .unwrap();
        for item in [
            actix_ws::Item::FirstText(chunk.clone()),
            actix_ws::Item::Continue(chunk.clone()),
        ] {
            conn.send(awc::ws::Message::Continuation(item))
                .await
                .unwrap();
        }
        let closed = tokio::time::timeout(Duration::from_secs(5), next_close(&mut conn)).await;
        assert_eq!(
            closed,
            Ok(Some(1013)),
            "no budget mid-message closes the socket"
        );
        assert_eq!(ingress.available_permits(), chunk.len());
    }

    #[actix_web::test]
    async fn ws_message_over_the_fragment_cap_closes_1009() {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (sk, _, _) = signing_key(1);
        let mut conn = connect(&mut srv, &sk, "env").await;
        assert_eq!(next_frame(&mut conn).await["type"], "welcome");

        let ack = serde_json::json!({ "type": "ack", "seq": u64::MAX }).to_string();
        for fragments in [MAX_MESSAGE_FRAGMENTS, MAX_MESSAGE_FRAGMENTS + 1] {
            let empty = actix_web::web::Bytes::new();
            let mut items = vec![actix_ws::Item::FirstText(ack.clone().into())];
            items.extend((2..fragments).map(|_| actix_ws::Item::Continue(empty.clone())));
            items.push(actix_ws::Item::Last(empty));
            for item in items {
                conn.send(awc::ws::Message::Continuation(item))
                    .await
                    .unwrap();
            }
            if fragments == MAX_MESSAGE_FRAGMENTS {
                assert_eq!(
                    next_frame(&mut conn).await,
                    serde_json::json!({ "type": "error", "error": "invalid_ack" }),
                    "a message at the cap is reassembled and handled"
                );
            }
        }
        let closed = tokio::time::timeout(Duration::from_secs(5), next_close(&mut conn)).await;
        assert_eq!(
            closed,
            Ok(Some(1009)),
            "a message over the cap closes the socket"
        );
        assert_eq!(
            h.state.tunnel.ingress.available_permits(),
            INGRESS_BUDGET_BYTES
        );
    }

    #[actix_web::test]
    async fn ws_bad_hello_closes_4401() {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (sk, _, _) = signing_key(1);
        let mut conn = srv.ws_at("/v1/tunnel").await.unwrap();
        assert_eq!(next_frame(&mut conn).await["type"], "challenge");
        let msg = crypto::tunnel_hello_message("wrong-nonce", "env");
        send_json(
            &mut conn,
            serde_json::json!({
                "type": "hello",
                "node_pub_b64": crypto::b64_encode(sk.verifying_key().as_bytes()),
                "environment_id": "env",
                "sig_b64": crypto::b64_encode(&sk.sign(msg.as_bytes()).to_bytes()),
            }),
        )
        .await;
        assert_eq!(next_close(&mut conn).await, Some(CLOSE_BAD_HELLO));
        assert_eq!(h.state.tunnel.connected_nodes(), 0);
    }

    #[test]
    fn a_session_close_is_queued_through_a_reserved_slot_when_the_queue_is_full() {
        let hub = TunnelHub::new();
        let reg = hub.register(NODE_B, "env", 0);
        for i in 0..QUEUE_CAPACITY as u64 {
            put(&hub, &data(NODE_A, NODE_B, "s", b"x", i), 0).unwrap();
        }
        // Fill the destination with in-flight data, so eviction cannot make room either.
        let mut sent = Vec::new();
        while let Next::Frame { seq, .. } = hub.next_for(NODE_B, reg.conn_id, 0) {
            sent.push(seq);
        }
        assert_eq!(
            put(&hub, &data(NODE_A, NODE_B, "s", b"y", 99), 0),
            Err(DeliverError::Capacity),
            "data is refused at capacity"
        );
        let close = signal(NODE_A, NODE_B, "s", SignalKind::SessionClose);
        put(&hub, &close, 0).expect("a close always gets a reserved slot");
        for seq in sent {
            hub.mark_written(NODE_B, reg.conn_id, seq);
            hub.ack(NODE_B, reg.conn_id, seq).unwrap();
        }
        let Next::Frame { frame, .. } = hub.next_for(NODE_B, reg.conn_id, 0) else {
            panic!("the close is delivered");
        };
        assert!(matches!(&*frame, RelayFrame::Signal(s) if s.kind == SignalKind::SessionClose));
        for _ in 1..CONTROL_SLOTS_PER_DEST {
            put(&hub, &close, 0).unwrap();
        }
        assert_eq!(
            put(&hub, &close, 0),
            Err(DeliverError::Capacity),
            "control is bounded"
        );
    }
}
