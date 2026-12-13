use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::sync::{Notify, mpsc, watch};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

use crate::client::{AkortClient, Inbound, Rpc};
use crate::command::Command;
use crate::outbox::{
    AppliedCursor, DeviceScope, DeviceStorage, LocalBatch, MemoryDeviceStorage, PendingIntent,
};
use crate::sync::{Collection, InterestSpec, InterestStatus, InterestTable, SyncAction};
use crate::v1::event::Change;
use crate::{ClientError, staging, v1};

const OUTBOUND_CAPACITY: usize = 1024;
const ROUTE_EVENT_RESIDENCY: usize = 1000;
const SEEN_EVENT_IDS: usize = 4096;
const MAX_STAGE_CHUNK: usize = 512 * 1024;
/// Largest compaction selection sent inline; anything bigger is staged as a sealed manifest.
pub const INLINE_COMPACT_SELECTION: usize = 512;
const RESUME_GROUP: usize = 100;
const MAX_BACKOFF_MS: u64 = 30_000;

/// Transport health of the one environment stream; cached views stay readable while reconnecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionState {
    #[default]
    Idle,
    Connecting,
    Live,
    Reconnecting {
        attempt: u32,
    },
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingPhase {
    Sending,
    Accepted,
    Unknown,
}

/// Local, tentative view of an outstanding intent; never an invented approval, pin switch or landing.
#[derive(Debug, Clone, PartialEq)]
pub enum PendingPreview {
    None,
    Queue {
        thread_id: String,
        text: String,
    },
    QueueEdit {
        item_id: String,
        held: Option<bool>,
        removed: bool,
    },
    Triage {
        finding_id: String,
        disposition: v1::TriageDisposition,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingCommand {
    pub client_request_id: String,
    pub method: &'static str,
    pub target: Option<v1::Target>,
    pub phase: PendingPhase,
    pub preview: PendingPreview,
}

/// One row of a thread's visible queue: confirmed items with tentative edits, then tentative appends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    pub item_id: String,
    pub order_key: String,
    pub held: bool,
    pub tentative: bool,
    pub text: Option<String>,
    pub revision: u64,
}

/// The confirmed `RecoveryBatch` projection behind **Connection restored · N leads paused — [Resume all]**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryBanner {
    pub recovery_id: String,
    pub unresolved_count: u64,
    pub total_leads: u64,
}

/// Queue edits a surface can request; the server alone advances one eligible item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueEdit {
    Replace(String),
    SetHeld(bool),
    Remove,
    MoveBefore(Option<String>),
}

/// Immutable projection published after every applied change; unchanged collections share their `Arc`.
#[derive(Debug, Clone, Default)]
pub struct StoreSnapshot {
    pub revision: u64,
    pub environment_id: String,
    pub connection: ConnectionState,
    pub interests: Arc<Vec<InterestStatus>>,
    pub missions: Arc<BTreeMap<String, v1::Mission>>,
    pub agents: Arc<BTreeMap<String, v1::Agent>>,
    pub waves: Arc<BTreeMap<String, v1::Wave>>,
    pub queue: Arc<BTreeMap<String, v1::QueueItem>>,
    pub transcript: Arc<BTreeMap<String, v1::TranscriptItem>>,
    pub requests: Arc<BTreeMap<String, v1::OwnerRequest>>,
    pub plan_nodes: Arc<BTreeMap<String, v1::PlanNode>>,
    pub findings: Arc<BTreeMap<String, v1::Finding>>,
    pub lane_gates: Arc<BTreeMap<String, v1::LaneGate>>,
    pub prs: Arc<BTreeMap<String, v1::PullRequest>>,
    pub pins: Arc<BTreeMap<String, v1::Pin>>,
    pub accounts: Arc<BTreeMap<String, v1::Account>>,
    pub route_events: Arc<BTreeMap<String, v1::RouteEvent>>,
    pub policies: Arc<BTreeMap<String, v1::FallbackPolicy>>,
    pub environments: Arc<BTreeMap<String, v1::Environment>>,
    pub recovery_batches: Arc<BTreeMap<String, v1::RecoveryBatch>>,
    pub recovery_leads: Arc<BTreeMap<(String, String), v1::RecoveryLeadEntry>>,
    pub recovery_outcomes: Arc<BTreeMap<(String, String), v1::RecoveryLeadOutcome>>,
    pub dismissed_recoveries: Arc<BTreeSet<String>>,
    pub receipts: Arc<BTreeMap<String, v1::Receipt>>,
    pub pending: Arc<BTreeMap<String, PendingCommand>>,
    pub drafts: Arc<BTreeMap<String, String>>,
    pub stale: Arc<BTreeSet<String>>,
}

fn rid(r: &Option<v1::Ref>) -> &str {
    r.as_ref().map_or("", |r| r.id.as_str())
}

fn rrev(r: &Option<v1::Ref>) -> u64 {
    r.as_ref().map_or(0, |r| r.revision)
}

fn upsert<T: Clone>(
    map: &mut Arc<BTreeMap<String, T>>,
    id: &str,
    revision: u64,
    item: T,
    rev_of: impl Fn(&T) -> u64,
) {
    if id.is_empty() {
        return;
    }
    if map
        .get(id)
        .is_some_and(|current| rev_of(current) > revision)
    {
        return;
    }
    Arc::make_mut(map).insert(id.to_owned(), item);
}

impl StoreSnapshot {
    /// The banner, driven solely by the confirmed `RecoveryBatch.unresolved_count`.
    pub fn recovery_banner(&self) -> Option<RecoveryBanner> {
        self.recovery_batches
            .values()
            .filter(|b| {
                b.unresolved_count > 0 && !self.dismissed_recoveries.contains(&b.recovery_id)
            })
            .max_by(|a, b| {
                let at = |x: &v1::RecoveryBatch| x.created_at.as_ref().map_or(0, |t| t.seconds);
                at(a)
                    .cmp(&at(b))
                    .then_with(|| a.recovery_id.cmp(&b.recovery_id))
            })
            .map(|b| RecoveryBanner {
                recovery_id: b.recovery_id.clone(),
                unresolved_count: b.unresolved_count,
                total_leads: b.total_leads,
            })
    }

    pub fn interest(&self, interest_id: &str) -> Option<&InterestStatus> {
        self.interests.iter().find(|i| i.interest_id == interest_id)
    }

    /// Unresolved owner requests ordered by blocking priority, age and stable source ID.
    pub fn open_requests(&self) -> Vec<&v1::OwnerRequest> {
        let mut open: Vec<&v1::OwnerRequest> = self
            .requests
            .values()
            .filter(|r| r.resolution.is_none())
            .collect();
        open.sort_by(|a, b| {
            let at = |r: &v1::OwnerRequest| r.created_at.as_ref().map_or(0, |t| t.seconds);
            b.blocking
                .cmp(&a.blocking)
                .then_with(|| at(a).cmp(&at(b)))
                .then_with(|| a.source_id.cmp(&b.source_id))
                .then_with(|| rid(&a.r#ref).cmp(rid(&b.r#ref)))
        });
        open
    }

    pub fn agent_by_thread(&self, thread_id: &str) -> Option<&v1::Agent> {
        self.agents.values().find(|a| a.thread_id == thread_id)
    }

    pub fn agent_mission(&self, agent_id: &str) -> Option<String> {
        let mut cursor = agent_id;
        for _ in 0..=self.agents.len() {
            let agent = self.agents.get(cursor)?;
            match agent.parent_id.as_deref().filter(|p| !p.is_empty()) {
                Some(parent) => cursor = parent,
                None => {
                    return self
                        .missions
                        .iter()
                        .find(|(_, m)| m.root_id == cursor)
                        .map(|(id, _)| id.clone());
                }
            }
        }
        None
    }

    /// Confirmed queue items with tentative edits applied, followed by tentative appends in submit order.
    pub fn queue_view(&self, thread_id: &str) -> Vec<QueueEntry> {
        let mut confirmed: Vec<&v1::QueueItem> = self
            .queue
            .values()
            .filter(|q| q.thread_id == thread_id)
            .collect();
        confirmed.sort_by(|a, b| a.order_key.cmp(&b.order_key));
        let mut out: Vec<QueueEntry> = Vec::new();
        for item in confirmed {
            let id = rid(&item.r#ref).to_owned();
            let mut held = item.held;
            let mut removed = false;
            for pending in self.pending.values() {
                if let PendingPreview::QueueEdit {
                    item_id,
                    held: h,
                    removed: r,
                } = &pending.preview
                    && item_id == &id
                {
                    held = h.unwrap_or(held);
                    removed |= *r;
                }
            }
            if !removed {
                out.push(QueueEntry {
                    item_id: id,
                    order_key: item.order_key.clone(),
                    held,
                    tentative: false,
                    text: None,
                    revision: rrev(&item.r#ref),
                });
            }
        }
        for pending in self.pending.values() {
            if let PendingPreview::Queue { thread_id: t, text } = &pending.preview
                && t == thread_id
            {
                out.push(QueueEntry {
                    item_id: pending.client_request_id.clone(),
                    order_key: String::new(),
                    held: false,
                    tentative: true,
                    text: Some(text.clone()),
                    revision: 0,
                });
            }
        }
        out
    }

    /// Findings on a lane without a disposition; each one blocks MarkDone and LandLane.
    pub fn untriaged(&self, lane_id: &str) -> Vec<&v1::Finding> {
        self.findings
            .values()
            .filter(|f| f.lane_id == lane_id && f.disposition.is_none())
            .filter(|f| f.state != Some(v1::FindingState::Resolved as i32))
            .collect()
    }

    pub fn pending_triage(&self, finding_id: &str) -> Option<v1::TriageDisposition> {
        self.pending.values().find_map(|p| match &p.preview {
            PendingPreview::Triage {
                finding_id: f,
                disposition,
            } if f == finding_id => Some(*disposition),
            _ => None,
        })
    }

    pub fn pins_on(&self, account_key: &str) -> usize {
        self.pins
            .values()
            .filter(|p| p.account_key == account_key)
            .count()
    }

    fn apply_change(&mut self, change: Change, seen: &mut BTreeSet<String>) {
        match change {
            Change::Agent(a) => {
                let (id, rev) = (rid(&a.r#ref).to_owned(), rrev(&a.r#ref));
                upsert(&mut self.agents, &id, rev, a, |x| rrev(&x.r#ref));
            }
            Change::Mission(m) => {
                let (id, rev) = (rid(&m.r#ref).to_owned(), rrev(&m.r#ref));
                upsert(&mut self.missions, &id, rev, m, |x| rrev(&x.r#ref));
            }
            Change::Wave(w) => {
                let (id, rev) = (rid(&w.r#ref).to_owned(), rrev(&w.r#ref));
                upsert(&mut self.waves, &id, rev, w, |x| rrev(&x.r#ref));
            }
            Change::QueueItem(q) => {
                let (id, rev) = (rid(&q.r#ref).to_owned(), rrev(&q.r#ref));
                upsert(&mut self.queue, &id, rev, q, |x| rrev(&x.r#ref));
            }
            Change::TranscriptItem(t) => {
                let (id, rev) = (rid(&t.r#ref).to_owned(), rrev(&t.r#ref));
                upsert(&mut self.transcript, &id, rev, t, |x| rrev(&x.r#ref));
            }
            Change::OwnerRequest(r) => {
                let (id, rev) = (rid(&r.r#ref).to_owned(), rrev(&r.r#ref));
                upsert(&mut self.requests, &id, rev, r, |x| rrev(&x.r#ref));
            }
            Change::PlanNode(n) => {
                Arc::make_mut(&mut self.lane_gates).remove(&n.id);
                let (id, rev) = (n.id.clone(), n.revision);
                upsert(&mut self.plan_nodes, &id, rev, n, |x| x.revision);
            }
            Change::Finding(f) => {
                Arc::make_mut(&mut self.lane_gates).remove(&f.lane_id);
                let (id, rev) = (rid(&f.r#ref).to_owned(), rrev(&f.r#ref));
                upsert(&mut self.findings, &id, rev, f, |x| rrev(&x.r#ref));
            }
            Change::Pin(p) => {
                let (id, rev) = (p.agent_id.clone(), p.generation);
                upsert(&mut self.pins, &id, rev, p, |x| x.generation);
            }
            Change::Account(a) => {
                let (id, rev) = (rid(&a.r#ref).to_owned(), rrev(&a.r#ref));
                upsert(&mut self.accounts, &id, rev, a, |x| rrev(&x.r#ref));
            }
            Change::RouteEvent(e) => {
                let (id, rev) = (rid(&e.r#ref).to_owned(), rrev(&e.r#ref));
                upsert(&mut self.route_events, &id, rev, e, |x| rrev(&x.r#ref));
                let events = Arc::make_mut(&mut self.route_events);
                while events.len() > ROUTE_EVENT_RESIDENCY {
                    events.pop_first();
                }
            }
            Change::Environment(e) => {
                let (id, rev) = (rid(&e.r#ref).to_owned(), rrev(&e.r#ref));
                upsert(&mut self.environments, &id, rev, e, |x| rrev(&x.r#ref));
            }
            Change::Receipt(r) => self.reduce_receipt(r, seen),
            Change::RecoveryBatch(b) => self.apply_recovery_batch(b),
            Change::RecoveryLead(l) => {
                Arc::make_mut(&mut self.recovery_leads)
                    .insert((l.recovery_id.clone(), l.lead_id.clone()), l);
            }
            Change::Deleted(r) => self.delete(&r),
            Change::Invalidated(r) => {
                Arc::make_mut(&mut self.stale).insert(r.kind.clone());
                if matches!(
                    r.kind.as_str(),
                    "pull_request" | "landing_stage" | "file_lock" | "lane_gate"
                ) {
                    Arc::make_mut(&mut self.lane_gates).clear();
                }
            }
        }
    }

    /// Accepts a batch only when its revision does not go backwards.
    fn apply_recovery_batch(&mut self, batch: v1::RecoveryBatch) {
        if self
            .recovery_batches
            .get(&batch.recovery_id)
            .is_some_and(|current| current.revision > batch.revision)
        {
            return;
        }
        Arc::make_mut(&mut self.recovery_batches).insert(batch.recovery_id.clone(), batch);
    }

    fn delete(&mut self, r: &v1::Ref) {
        fn remove<T: Clone>(map: &mut Arc<BTreeMap<String, T>>, id: &str) {
            if map.contains_key(id) {
                Arc::make_mut(map).remove(id);
            }
        }
        match r.kind.as_str() {
            "agent" => remove(&mut self.agents, &r.id),
            "mission" => remove(&mut self.missions, &r.id),
            "queue_item" => remove(&mut self.queue, &r.id),
            "transcript_item" => remove(&mut self.transcript, &r.id),
            "owner_request" => remove(&mut self.requests, &r.id),
            "plan_node" => {
                remove(&mut self.plan_nodes, &r.id);
                remove(&mut self.lane_gates, &r.id);
            }
            "finding" => remove(&mut self.findings, &r.id),
            "pin" => {
                let agent = r.id.trim_start_matches("pin-").to_owned();
                if self
                    .pins
                    .get(&agent)
                    .is_some_and(|p| p.generation < r.revision)
                {
                    Arc::make_mut(&mut self.pins).remove(&agent);
                }
            }
            other => {
                Arc::make_mut(&mut self.stale).insert(other.to_owned());
            }
        }
    }

    /// A later acceptance never regresses a terminal phase; rejection removes only that intent.
    fn reduce_receipt(&mut self, receipt: v1::Receipt, seen: &mut BTreeSet<String>) {
        let id = receipt.client_request_id.clone();
        let phase = receipt
            .phase
            .and_then(|p| v1::ReceiptPhase::try_from(p).ok());
        let terminal = |p: Option<v1::ReceiptPhase>| {
            matches!(
                p,
                Some(
                    v1::ReceiptPhase::Completed
                        | v1::ReceiptPhase::Rejected
                        | v1::ReceiptPhase::Failed
                )
            )
        };
        let regresses = self.receipts.get(&id).is_some_and(|current| {
            terminal(
                current
                    .phase
                    .and_then(|p| v1::ReceiptPhase::try_from(p).ok()),
            ) && !terminal(phase)
        });
        if !regresses {
            Arc::make_mut(&mut self.receipts).insert(id.clone(), receipt.clone());
        }
        if !self.pending.contains_key(&id) {
            return;
        }
        let settled = match phase {
            Some(v1::ReceiptPhase::Rejected | v1::ReceiptPhase::Failed) => true,
            Some(v1::ReceiptPhase::Accepted | v1::ReceiptPhase::Completed) => {
                seen.contains(&id) || self.confirmed(receipt.result.as_ref())
            }
            None => false,
        };
        if settled {
            Arc::make_mut(&mut self.pending).remove(&id);
        } else if let Some(p) = Arc::make_mut(&mut self.pending).get_mut(&id) {
            p.phase = PendingPhase::Accepted;
        }
    }

    /// Whether the receipt's result is already visible in confirmed state (or is not a tracked entity).
    fn confirmed(&self, result: Option<&v1::Ref>) -> bool {
        let Some(r) = result else { return true };
        let at_least = |rev: Option<u64>| rev.is_some_and(|rev| rev >= r.revision);
        match r.kind.as_str() {
            "agent" => at_least(self.agents.get(&r.id).map(|x| rrev(&x.r#ref))),
            "mission" => at_least(self.missions.get(&r.id).map(|x| rrev(&x.r#ref))),
            "queue_item" => {
                at_least(self.queue.get(&r.id).map(|x| rrev(&x.r#ref)))
                    || !self.queue.contains_key(&r.id)
            }
            "transcript_item" => at_least(self.transcript.get(&r.id).map(|x| rrev(&x.r#ref))),
            "owner_request" => at_least(self.requests.get(&r.id).map(|x| rrev(&x.r#ref))),
            "plan_node" => at_least(self.plan_nodes.get(&r.id).map(|x| x.revision)),
            "finding" => at_least(self.findings.get(&r.id).map(|x| rrev(&x.r#ref))),
            "account" => at_least(self.accounts.get(&r.id).map(|x| rrev(&x.r#ref))),
            _ => true,
        }
    }
}

/// Rows of one snapshot page set, applied atomically with the buffered deltas.
#[allow(clippy::large_enum_variant)]
enum Loaded {
    Change(Change),
    Pr(v1::PullRequest),
    Policy(v1::FallbackPolicy),
}

struct State {
    view: StoreSnapshot,
    table: InterestTable,
    commands: BTreeMap<String, Command>,
    seen: BTreeSet<String>,
    seen_order: VecDeque<String>,
}

impl State {
    fn note_request_event(&mut self, id: &str) {
        if self.seen.insert(id.to_owned()) {
            self.seen_order.push_back(id.to_owned());
            while self.seen_order.len() > SEEN_EVENT_IDS {
                if let Some(old) = self.seen_order.pop_front() {
                    self.seen.remove(&old);
                }
            }
        }
    }

    fn apply_event(&mut self, event: v1::Event) {
        let Some(change) = event.change else { return };
        if let Some(id) = event.client_request_id.as_deref()
            && !matches!(change, Change::Receipt(_))
        {
            self.note_request_event(id);
            if self.view.pending.contains_key(id) {
                Arc::make_mut(&mut self.view.pending).remove(id);
            }
        }
        self.view.apply_change(change, &mut self.seen);
    }
}

struct Link {
    session: u64,
    outbound: Option<mpsc::Sender<v1::ClientFrame>>,
    closed: bool,
    supervising: bool,
}

struct Inner {
    client: Arc<dyn AkortClient>,
    scope: DeviceScope,
    storage: Arc<dyn DeviceStorage>,
    state: Mutex<State>,
    published: RwLock<Arc<StoreSnapshot>>,
    revision: watch::Sender<u64>,
    link: Mutex<Link>,
    wake: Notify,
}

/// Reactive snapshot + event-delta reducer over any `AkortClient`; one per paired environment, shared by every window.
#[derive(Clone)]
pub struct AkortStore {
    inner: Arc<Inner>,
}

impl AkortStore {
    pub fn new(client: Arc<dyn AkortClient>, scope: DeviceScope) -> Self {
        Self::with_storage(client, scope, Arc::new(MemoryDeviceStorage::new()))
    }

    pub fn with_storage(
        client: Arc<dyn AkortClient>,
        scope: DeviceScope,
        storage: Arc<dyn DeviceStorage>,
    ) -> Self {
        let view = StoreSnapshot {
            environment_id: scope.environment_id.clone(),
            ..Default::default()
        };
        let (revision, _) = watch::channel(0);
        Self {
            inner: Arc::new(Inner {
                client,
                storage,
                state: Mutex::new(State {
                    table: InterestTable::new(scope.environment_id.clone()),
                    view: view.clone(),
                    commands: BTreeMap::new(),
                    seen: BTreeSet::new(),
                    seen_order: VecDeque::new(),
                }),
                scope,
                published: RwLock::new(Arc::new(view)),
                revision,
                link: Mutex::new(Link {
                    session: 0,
                    outbound: None,
                    closed: false,
                    supervising: false,
                }),
                wake: Notify::new(),
            }),
        }
    }

    pub fn client(&self) -> Arc<dyn AkortClient> {
        self.inner.client.clone()
    }

    pub fn scope(&self) -> &DeviceScope {
        &self.inner.scope
    }

    /// The latest complete projection; cheap to clone and safe to hold across frames.
    pub fn snapshot(&self) -> Arc<StoreSnapshot> {
        self.inner.published.read().clone()
    }

    /// Revision notifications for GPUI `Entity<AkortStore>` or UniFFI observers; no polling or idle repaint.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.inner.revision.subscribe()
    }

    /// Resolves with the first snapshot satisfying `pred`, waiting on change notifications only.
    pub fn wait_for(
        &self,
        pred: impl Fn(&StoreSnapshot) -> bool + Send + 'static,
    ) -> Rpc<Arc<StoreSnapshot>> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let mut rx = inner.revision.subscribe();
            loop {
                let snapshot = inner.published.read().clone();
                if pred(&snapshot) {
                    return Ok(snapshot);
                }
                rx.changed().await.map_err(|_| ClientError::Closed)?;
            }
        })
    }

    /// Starts the per-environment transport supervisor; reconnects with jittered capped backoff.
    pub fn start(&self) {
        {
            let mut link = self.inner.link.lock();
            link.closed = false;
            if std::mem::replace(&mut link.supervising, true) {
                return;
            }
        }
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            supervise(weak.clone()).await;
            if let Some(inner) = weak.upgrade() {
                inner.link.lock().supervising = false;
            }
        });
    }

    /// Closes the environment stream. Agents keep running on their host.
    pub fn close(&self) {
        let mut link = self.inner.link.lock();
        link.closed = true;
        link.outbound = None;
        drop(link);
        self.inner.set_connection(ConnectionState::Closed);
        self.inner.wake.notify_one();
    }

    /// Explicit Retry, network-up or foreground: drop the current stream and reconnect immediately.
    pub fn reconnect_now(&self) {
        self.inner.link.lock().outbound = None;
        self.inner.wake.notify_one();
    }

    /// Registers (or replaces) an interest; its snapshot loads at the server's cut and later deltas apply in order.
    pub fn open_interest(&self, spec: InterestSpec) {
        let frame = {
            let mut state = self.inner.state.lock();
            let frame = state.table.subscribe(spec);
            self.inner.publish(&mut state);
            frame
        };
        self.inner.send(frame);
    }

    pub fn close_interest(&self, interest_id: &str) {
        let frame = {
            let mut state = self.inner.state.lock();
            let frame = state.table.close(interest_id);
            self.inner.publish(&mut state);
            frame
        };
        if let Some(frame) = frame {
            self.inner.send(frame);
        }
    }

    /// Opens the environment-wide interest covering missions, waves, requests, plan, PRs, routing, machines and recovery.
    pub fn open_environment_interest(&self) {
        self.open_interest(InterestSpec {
            interest_id: "environment".to_owned(),
            collection: Collection::All,
            target: v1::Target::default(),
            filter: String::new(),
            page_size: 0,
        });
    }

    pub fn set_draft(&self, thread_id: &str, text: &str) {
        let mut state = self.inner.state.lock();
        let drafts = Arc::make_mut(&mut state.view.drafts);
        if text.is_empty() {
            drafts.remove(thread_id);
        } else {
            drafts.insert(thread_id.to_owned(), text.to_owned());
        }
        self.inner.publish(&mut state);
    }

    /// Hides the banner without authorizing execution; the batch stays accessible.
    pub fn dismiss_recovery(&self, recovery_id: &str) {
        let mut state = self.inner.state.lock();
        Arc::make_mut(&mut state.view.dismissed_recoveries).insert(recovery_id.to_owned());
        self.inner.publish(&mut state);
    }

    /// Merges attempt outcomes per lead only; never touches the confirmed `RecoveryBatch` or banner count.
    pub fn merge_resume_outcomes(&self, response: &v1::ResumeAllResponse) {
        let mut state = self.inner.state.lock();
        let outcomes = Arc::make_mut(&mut state.view.recovery_outcomes);
        for outcome in &response.outcomes {
            outcomes.insert(
                (response.recovery_id.clone(), outcome.lead_id.clone()),
                outcome.clone(),
            );
        }
        self.inner.publish(&mut state);
    }

    pub fn receipt(&self, query: v1::ReceiptQuery) -> Rpc<v1::ReceiptLookup> {
        self.inner.client.get_receipt(query)
    }

    /// Submits any receipt-returning write through the outbox.
    pub fn submit(&self, command: Command) -> Rpc<v1::Receipt> {
        Inner::submit(self.inner.clone(), command, PendingPreview::None)
    }

    /// Reconciles every intent whose outcome is unknown via `GetReceipt` on the same environment and device.
    pub fn reconcile_pending(&self) -> Rpc<Vec<v1::Receipt>> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let ids: Vec<String> = {
                let state = inner.state.lock();
                state
                    .view
                    .pending
                    .values()
                    .filter(|p| p.phase == PendingPhase::Unknown)
                    .map(|p| p.client_request_id.clone())
                    .collect()
            };
            let mut out = Vec::new();
            for id in ids {
                out.push(Inner::reconcile(inner.clone(), id).await?);
            }
            Ok(out)
        })
    }

    /// Restores persisted intents after restart and reconciles each one by receipt before any resend.
    pub fn restore_outbox(&self) -> Rpc<Vec<v1::Receipt>> {
        let inner = self.inner.clone();
        let store = self.clone();
        Box::pin(async move {
            let local = inner.storage.load(inner.scope.clone()).await?;
            {
                let mut state = inner.state.lock();
                for intent in local.intents.values() {
                    let Some(command) = Command::decode(&intent.method, &intent.payload) else {
                        continue;
                    };
                    let pending = PendingCommand {
                        client_request_id: intent.client_request_id.clone(),
                        method: command.method(),
                        target: command.meta().and_then(|m| m.target.clone()),
                        phase: PendingPhase::Unknown,
                        preview: PendingPreview::None,
                    };
                    Arc::make_mut(&mut state.view.pending)
                        .insert(intent.client_request_id.clone(), pending);
                    state
                        .commands
                        .insert(intent.client_request_id.clone(), command);
                }
                inner.publish(&mut state);
            }
            store.reconcile_pending().await
        })
    }

    fn target(&self) -> v1::Target {
        v1::Target {
            environment_id: self.inner.scope.environment_id.clone(),
            ..Default::default()
        }
    }

    fn meta(&self, target: v1::Target, expected_revision: u64) -> Option<v1::CommandMeta> {
        Some(v1::CommandMeta {
            client_request_id: String::new(),
            target: Some(target),
            expected_revision,
            device_id: self.inner.scope.device_id.clone(),
        })
    }

    /// Seals bytes environment-wide; prefer `stage_for` with the consuming command's target.
    pub fn stage(&self, purpose: v1::StagePurpose, bytes: Vec<u8>) -> Rpc<v1::Ref> {
        self.stage_for(purpose, self.target(), bytes)
    }

    /// Seals bytes through `StageBatch` chunks consumable only by this principal's commands for `target`.
    pub fn stage_for(
        &self,
        purpose: v1::StagePurpose,
        target: v1::Target,
        bytes: Vec<u8>,
    ) -> Rpc<v1::Ref> {
        let store = self.clone();
        Box::pin(async move {
            let batch_id = akort_proto::new_request_id();
            let digest = staging::digest(&bytes);
            let chunks: Vec<&[u8]> = if bytes.is_empty() {
                vec![&[][..]]
            } else {
                bytes.chunks(MAX_STAGE_CHUNK).collect()
            };
            let last = chunks.len() - 1;
            let mut sealed = None;
            for (ordinal, chunk) in chunks.into_iter().enumerate() {
                let request = v1::StageBatchRequest {
                    meta: store.meta(target.clone(), 0),
                    batch_id: batch_id.clone(),
                    purpose: Some(purpose as i32),
                    ordinal: ordinal as u64,
                    digest: digest.clone(),
                    chunk: chunk.to_vec(),
                    final_chunk: ordinal == last,
                };
                let receipt = store.submit(Command::StageBatch(request)).await?;
                if receipt.phase == Some(v1::ReceiptPhase::Rejected as i32) {
                    return Err(ClientError::InvalidArgument(format!(
                        "staging rejected: {:?}",
                        receipt.issue
                    )));
                }
                sealed = receipt.result;
            }
            sealed
                .ok_or_else(|| ClientError::InvalidArgument("staging returned no reference".into()))
        })
    }

    fn thread_target(&self, thread_id: &str) -> v1::Target {
        let snapshot = self.snapshot();
        let entity_id = snapshot
            .agent_by_thread(thread_id)
            .map(|a| rid(&a.r#ref).to_owned());
        let mission_id = entity_id
            .as_deref()
            .and_then(|id| snapshot.agent_mission(id));
        v1::Target {
            mission_id,
            thread_id: Some(thread_id.to_owned()),
            entity_id,
            ..self.target()
        }
    }

    pub fn queue_message(&self, thread_id: &str, text: &str) -> Rpc<v1::Receipt> {
        let store = self.clone();
        let (thread_id, text) = (thread_id.to_owned(), text.to_owned());
        Box::pin(async move {
            let target = store.thread_target(&thread_id);
            let stage_target = if target.mission_id.is_some() && target.entity_id.is_some() {
                target.clone()
            } else {
                store.target()
            };
            let message_ref = store
                .stage_for(
                    v1::StagePurpose::MessageBody,
                    stage_target,
                    text.clone().into_bytes(),
                )
                .await?;
            let request = v1::QueueRequest {
                meta: store.meta(target, 0),
                message_ref: Some(message_ref),
            };
            Inner::submit(
                store.inner.clone(),
                Command::Queue(request),
                PendingPreview::Queue { thread_id, text },
            )
            .await
        })
    }

    pub fn send_message(&self, thread_id: &str, text: &str) -> Rpc<v1::Receipt> {
        let store = self.clone();
        let (thread_id, text) = (thread_id.to_owned(), text.to_owned());
        Box::pin(async move {
            let target = store.thread_target(&thread_id);
            let stage_target = if target.mission_id.is_some() && target.entity_id.is_some() {
                target.clone()
            } else {
                store.target()
            };
            let message_ref = store
                .stage_for(
                    v1::StagePurpose::MessageBody,
                    stage_target,
                    text.into_bytes(),
                )
                .await?;
            let request = v1::SendRequest {
                meta: store.meta(target, 0),
                message_ref: Some(message_ref),
            };
            store.submit(Command::Send(request)).await
        })
    }

    /// Enter: sends only when the agent is idle without backlog, otherwise queues.
    pub fn enter_message(&self, thread_id: &str, text: &str) -> Rpc<v1::Receipt> {
        let snapshot = self.snapshot();
        let idle = snapshot.agent_by_thread(thread_id).is_some_and(|a| {
            matches!(
                a.state.and_then(|s| v1::AgentState::try_from(s).ok()),
                Some(v1::AgentState::Done | v1::AgentState::Stopped | v1::AgentState::Failed)
            )
        });
        if idle && snapshot.queue_view(thread_id).is_empty() {
            self.send_message(thread_id, text)
        } else {
            self.queue_message(thread_id, text)
        }
    }

    pub fn edit_queue(&self, item_id: &str, edit: QueueEdit) -> Rpc<v1::Receipt> {
        use v1::edit_queue_request::Edit;
        let store = self.clone();
        let item_id = item_id.to_owned();
        Box::pin(async move {
            let snapshot = store.snapshot();
            let item = snapshot
                .queue
                .get(&item_id)
                .cloned()
                .ok_or_else(|| ClientError::NotFound(format!("queue item {item_id}")))?;
            let (edit, before, preview) = match edit {
                QueueEdit::Replace(text) => {
                    let r = store
                        .stage(v1::StagePurpose::MessageBody, text.into_bytes())
                        .await?;
                    (Edit::ReplaceMessageRef(r), None, PendingPreview::None)
                }
                QueueEdit::SetHeld(held) => (
                    Edit::SetHeld(held),
                    None,
                    PendingPreview::QueueEdit {
                        item_id: item_id.clone(),
                        held: Some(held),
                        removed: false,
                    },
                ),
                QueueEdit::Remove => (
                    Edit::Remove(v1::QueueRemove {}),
                    None,
                    PendingPreview::QueueEdit {
                        item_id: item_id.clone(),
                        held: None,
                        removed: true,
                    },
                ),
                QueueEdit::MoveBefore(before) => {
                    (Edit::Move(v1::QueueMove {}), before, PendingPreview::None)
                }
            };
            let target = v1::Target {
                thread_id: Some(item.thread_id.clone()),
                entity_id: Some(item_id.clone()),
                ..store.target()
            };
            let request = v1::EditQueueRequest {
                meta: store.meta(target, rrev(&item.r#ref)),
                item_id,
                edit: Some(edit),
                before_id: before,
            };
            Inner::submit(store.inner.clone(), Command::EditQueue(request), preview).await
        })
    }

    /// Steers the named active turn; a stale turn is rejected and the caller keeps its draft.
    pub fn steer_agent(
        &self,
        agent_id: &str,
        turn_id: &str,
        method: v1::SteerMethod,
        text: Option<String>,
        promote_item_id: Option<String>,
    ) -> Rpc<v1::Receipt> {
        let store = self.clone();
        let (agent_id, turn_id) = (agent_id.to_owned(), turn_id.to_owned());
        Box::pin(async move {
            let target = store.agent_target(&agent_id);
            let message_ref = match text {
                Some(text) => Some(
                    store
                        .stage_for(
                            v1::StagePurpose::MessageBody,
                            target.clone(),
                            text.into_bytes(),
                        )
                        .await?,
                ),
                None => None,
            };
            let request = v1::SteerRequest {
                meta: store.meta(target, 0),
                turn_id,
                method: Some(method as i32),
                message_ref,
                promote_item_id,
            };
            store.submit(Command::Steer(request)).await
        })
    }

    fn agent_target(&self, agent_id: &str) -> v1::Target {
        let snapshot = self.snapshot();
        v1::Target {
            entity_id: Some(agent_id.to_owned()),
            thread_id: snapshot.agents.get(agent_id).map(|a| a.thread_id.clone()),
            ..self.target()
        }
    }

    pub fn stop_agent(&self, agent_id: &str, turn_id: &str) -> Rpc<v1::Receipt> {
        let request = v1::StopAgentRequest {
            meta: self.meta(self.agent_target(agent_id), 0),
            turn_id: turn_id.to_owned(),
        };
        self.submit(Command::StopAgent(request))
    }

    fn mission_target(&self, mission_id: &str) -> v1::Target {
        v1::Target {
            mission_id: Some(mission_id.to_owned()),
            ..self.target()
        }
    }

    pub fn pause_tree(&self, mission_id: &str) -> Rpc<v1::Receipt> {
        let request = v1::PauseTreeRequest {
            meta: self.meta(self.mission_target(mission_id), 0),
        };
        self.submit(Command::PauseTree(request))
    }

    pub fn resume_tree(&self, mission_id: &str) -> Rpc<v1::Receipt> {
        let request = v1::ResumeTreeRequest {
            meta: self.meta(self.mission_target(mission_id), 0),
        };
        self.submit(Command::ResumeTree(request))
    }

    pub fn answer_request(&self, request_id: &str, answer: v1::RequestAnswer) -> Rpc<v1::Receipt> {
        let revision = self
            .snapshot()
            .requests
            .get(request_id)
            .map_or(0, |r| rrev(&r.r#ref));
        let target = v1::Target {
            entity_id: Some(request_id.to_owned()),
            ..self.target()
        };
        let request = v1::AnswerRequestRequest {
            meta: self.meta(target, revision),
            request_id: request_id.to_owned(),
            answer: Some(answer),
        };
        self.submit(Command::AnswerRequest(request))
    }

    pub fn triage_finding(
        &self,
        finding_id: &str,
        disposition: v1::TriageDisposition,
        reason: Option<String>,
        prerequisite: Option<v1::Ref>,
    ) -> Rpc<v1::Receipt> {
        let snapshot = self.snapshot();
        let finding = snapshot.findings.get(finding_id);
        let target = v1::Target {
            entity_id: Some(finding_id.to_owned()),
            node_id: finding.map(|f| f.lane_id.clone()),
            ..self.target()
        };
        let request = v1::TriageFindingRequest {
            meta: self.meta(target, finding.map_or(0, |f| rrev(&f.r#ref))),
            disposition: Some(disposition as i32),
            reason,
            revisit_when: None,
            assignee: None,
            prerequisite,
        };
        let preview = PendingPreview::Triage {
            finding_id: finding_id.to_owned(),
            disposition,
        };
        Inner::submit(self.inner.clone(), Command::TriageFinding(request), preview)
    }

    fn node_target(&self, node_id: &str) -> (v1::Target, u64) {
        let revision = self
            .snapshot()
            .plan_nodes
            .get(node_id)
            .map_or(0, |n| n.revision);
        (
            v1::Target {
                node_id: Some(node_id.to_owned()),
                ..self.target()
            },
            revision,
        )
    }

    pub fn review_submit(
        &self,
        node_id: &str,
        reviewed_sha: &str,
        review_slot_id: &str,
        verdict: v1::ReviewVerdict,
    ) -> Rpc<v1::Receipt> {
        let generation = self
            .snapshot()
            .plan_nodes
            .get(node_id)
            .map_or(0, |n| n.review_generation);
        let (target, revision) = self.node_target(node_id);
        let request = v1::ReviewSubmitRequest {
            meta: self.meta(target, revision),
            reviewed_sha: reviewed_sha.to_owned(),
            review_slot_id: review_slot_id.to_owned(),
            review_generation: generation,
            verdict: Some(verdict),
        };
        self.submit(Command::ReviewSubmit(request))
    }

    pub fn mark_done(&self, node_id: &str) -> Rpc<v1::Receipt> {
        let (target, revision) = self.node_target(node_id);
        self.submit(Command::MarkDone(v1::MarkDoneRequest {
            meta: self.meta(target, revision),
        }))
    }

    pub fn land_lane(&self, node_id: &str, head_sha: &str) -> Rpc<v1::Receipt> {
        let (target, revision) = self.node_target(node_id);
        let request = v1::LandLaneRequest {
            meta: self.meta(target, revision),
            head_sha: head_sha.to_owned(),
            attestation_ref: None,
        };
        self.submit(Command::LandLane(request))
    }

    /// Compacts `selection`; more than `INLINE_COMPACT_SELECTION` rows go through a staged manifest.
    pub fn compact_plan(
        &self,
        milestone_id: &str,
        selection: Vec<v1::NodeRevisionPrecondition>,
    ) -> Rpc<v1::Receipt> {
        let store = self.clone();
        let milestone_id = milestone_id.to_owned();
        Box::pin(async move {
            let target = v1::Target {
                entity_id: Some(milestone_id.clone()),
                ..store.target()
            };
            let (selection, selection_ref) = if selection.len() > INLINE_COMPACT_SELECTION {
                let staged = store
                    .stage_for(
                        v1::StagePurpose::PlanCompactSelection,
                        target.clone(),
                        staging::encode_rows(&selection),
                    )
                    .await?;
                (Vec::new(), Some(staged))
            } else {
                (selection, None)
            };
            let request = v1::CompactPlanRequest {
                meta: store.meta(target, 0),
                milestone_id,
                selection,
                selection_ref,
            };
            store.submit(Command::CompactPlan(request)).await
        })
    }

    /// Fetches the lane gate and caches it until a plan, finding or PR change invalidates it.
    pub fn lane_gate(&self, node_id: &str) -> Rpc<v1::LaneGate> {
        let inner = self.inner.clone();
        let (target, _) = self.node_target(node_id);
        let node_id = node_id.to_owned();
        Box::pin(async move {
            let gate = inner.client.get_lane_gate(target).await?;
            let mut state = inner.state.lock();
            Arc::make_mut(&mut state.view.lane_gates).insert(node_id, gate.clone());
            inner.publish(&mut state);
            Ok(gate)
        })
    }

    pub fn spawn(
        &self,
        parent_id: &str,
        role_key: &str,
        route_ref: Option<v1::Ref>,
    ) -> Rpc<v1::Receipt> {
        let request = v1::SpawnRequest {
            meta: self.meta(self.agent_target(parent_id), 0),
            parent_id: parent_id.to_owned(),
            role_key: role_key.to_owned(),
            stages_ref: None,
            route_ref,
            wave_id: None,
        };
        self.submit(Command::Spawn(request))
    }

    pub fn set_account_status(
        &self,
        harness_id: &str,
        account_id: &str,
        status: v1::AccountLifecycleStatus,
        drain_policy: v1::AccountDrainPolicy,
    ) -> Rpc<v1::Receipt> {
        self.submit(Command::SetAccountStatus(v1::SetAccountStatusRequest {
            harness_id: harness_id.to_owned(),
            account_id: account_id.to_owned(),
            status: Some(status as i32),
            drain_policy: Some(drain_policy as i32),
            idempotency_key: String::new(),
        }))
    }

    /// Stages the ordered chain and stores the policy; the reducer never chooses an account.
    pub fn set_fallback_policy(
        &self,
        policy: v1::FallbackPolicy,
        entries: Vec<v1::FallbackEntry>,
    ) -> Rpc<v1::Receipt> {
        let store = self.clone();
        Box::pin(async move {
            let revision = policy.r#ref.as_ref().map_or(0, |r| r.revision);
            let entries_ref = if entries.is_empty() {
                None
            } else {
                Some(
                    store
                        .stage(
                            v1::StagePurpose::FallbackChain,
                            staging::encode_rows(&entries),
                        )
                        .await?,
                )
            };
            let request = v1::SetFallbackPolicyRequest {
                meta: store.meta(store.target(), revision),
                policy: Some(policy),
                entries_ref,
            };
            store.submit(Command::SetFallbackPolicy(request)).await
        })
    }

    pub fn failback(&self, agent_id: &str, pin_generation: u64) -> Rpc<v1::Receipt> {
        let request = v1::FailbackRequest {
            meta: self.meta(self.agent_target(agent_id), 0),
            pin_generation,
        };
        self.submit(Command::Failback(request))
    }

    pub fn handoff_mission(
        &self,
        mission_id: &str,
        destination_id: &str,
        checkpoint_ref: Option<v1::Ref>,
        handoff_fence: u64,
    ) -> Rpc<v1::Receipt> {
        let request = v1::HandoffMissionRequest {
            meta: self.meta(self.mission_target(mission_id), 0),
            destination_id: destination_id.to_owned(),
            checkpoint_ref,
            handoff_fence,
        };
        self.submit(Command::HandoffMission(request))
    }

    pub fn list_recovery_leads(
        &self,
        request: v1::ListRecoveryLeadsRequest,
    ) -> Rpc<v1::ListRecoveryLeadsResponse> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let response = inner.client.list_recovery_leads(request).await?;
            let mut state = inner.state.lock();
            let leads = Arc::make_mut(&mut state.view.recovery_leads);
            for lead in &response.leads {
                leads.insert(
                    (lead.recovery_id.clone(), lead.lead_id.clone()),
                    lead.clone(),
                );
            }
            inner.publish(&mut state);
            Ok(response)
        })
    }

    /// Submits one bounded group under one key; a lost reply replays the same key to read the durable result.
    pub fn resume_all(
        &self,
        recovery_id: &str,
        lead_ids: Vec<String>,
    ) -> Rpc<v1::ResumeAllResponse> {
        let request = v1::ResumeAllRequest {
            recovery_id: recovery_id.to_owned(),
            lead_ids,
            idempotency_key: akort_proto::new_request_id(),
        };
        self.resume_all_with(request)
    }

    pub fn resume_all_with(&self, request: v1::ResumeAllRequest) -> Rpc<v1::ResumeAllResponse> {
        let store = self.clone();
        Box::pin(async move {
            let intent = PendingIntent {
                client_request_id: request.idempotency_key.clone(),
                method: "resume_all".to_owned(),
                payload: prost::Message::encode_to_vec(&request),
            };
            let mut batch = LocalBatch::new(store.inner.scope.clone());
            batch.put_intents.push(intent);
            store.inner.storage.commit(batch).await?;
            let response = match store.inner.client.resume_all(request.clone()).await {
                Err(error) if error.is_transport() => {
                    store.inner.client.resume_all(request.clone()).await?
                }
                other => other?,
            };
            let mut batch = LocalBatch::new(store.inner.scope.clone());
            batch.remove_intents.push(request.idempotency_key.clone());
            store.inner.storage.commit(batch).await?;
            store.merge_resume_outcomes(&response);
            store.refresh_recovery().await?;
            Ok(response)
        })
    }

    pub fn list_recovery_outcomes(
        &self,
        request: v1::ListRecoveryOutcomesRequest,
    ) -> Rpc<v1::ResumeAllResponse> {
        let store = self.clone();
        Box::pin(async move {
            let response = store.inner.client.list_recovery_outcomes(request).await?;
            store.merge_resume_outcomes(&response);
            Ok(response)
        })
    }

    /// Explicit Retry: refresh membership and resume only unresolved leads with fresh keys.
    pub fn retry_unresolved(&self, recovery_id: &str) -> Rpc<Vec<v1::ResumeAllResponse>> {
        let store = self.clone();
        let recovery_id = recovery_id.to_owned();
        Box::pin(async move {
            let mut unresolved = Vec::new();
            let mut token = String::new();
            loop {
                let page = store
                    .list_recovery_leads(v1::ListRecoveryLeadsRequest {
                        recovery_id: recovery_id.clone(),
                        page: Some(v1::PageRequest {
                            page_size: 0,
                            page_token: token,
                        }),
                    })
                    .await?;
                unresolved.extend(
                    page.leads
                        .into_iter()
                        .filter(|l| l.unresolved)
                        .map(|l| l.lead_id),
                );
                let info = page.page_info.unwrap_or_default();
                if !info.has_more {
                    break;
                }
                token = info.next_page_token;
            }
            let mut out = Vec::new();
            for group in unresolved.chunks(RESUME_GROUP) {
                out.push(store.resume_all(&recovery_id, group.to_vec()).await?);
            }
            Ok(out)
        })
    }

    /// Re-reads the confirmed recovery batches; stale revisions never overwrite newer ones.
    pub fn refresh_recovery(&self) -> Rpc<()> {
        let inner = self.inner.clone();
        let target = self.target();
        Box::pin(async move {
            let response = inner
                .client
                .list_recovery_batches(v1::ListRecoveryBatchesRequest {
                    window: Some(v1::Window {
                        target: Some(target),
                        ..Default::default()
                    }),
                })
                .await?;
            let mut state = inner.state.lock();
            for batch in response.rows {
                state.view.apply_recovery_batch(batch);
            }
            inner.publish(&mut state);
            Ok(())
        })
    }

    /// ⌘K: resolves the scope prefix client-side and pages hits by cursor.
    pub fn search(&self, raw_query: &str, page: v1::PageRequest) -> Rpc<v1::SearchResponse> {
        let (query, kinds) = crate::search::parse_query(raw_query);
        let request = v1::SearchRequest {
            window: Some(v1::Window {
                target: Some(self.target()),
                page: Some(page),
                ..Default::default()
            }),
            query,
            kinds: kinds.into_iter().map(|k| k as i32).collect(),
            context: Some(self.target()),
        };
        self.inner.client.search(request)
    }
}

impl Inner {
    fn set_connection(&self, connection: ConnectionState) {
        let mut state = self.state.lock();
        if state.view.connection != connection {
            state.view.connection = connection;
            self.publish(&mut state);
        }
    }

    /// Publishes under the state lock so revisions never go backwards.
    fn publish(&self, state: &mut State) {
        state.view.revision += 1;
        state.view.interests = Arc::new(state.table.statuses());
        let snapshot = Arc::new(state.view.clone());
        let revision = snapshot.revision;
        *self.published.write() = snapshot;
        self.revision.send_replace(revision);
    }

    fn send(&self, frame: v1::ClientFrame) {
        let link = self.link.lock();
        if let Some(outbound) = &link.outbound
            && outbound.try_send(frame).is_err()
        {
            drop(link);
            self.link.lock().outbound = None;
            self.wake.notify_one();
        }
    }

    fn submit(inner: Arc<Self>, command: Command, preview: PendingPreview) -> Rpc<v1::Receipt> {
        Box::pin(async move {
            let mut command = command;
            let id = command.bind(&inner.scope.environment_id, &inner.scope.device_id);
            let mut batch = LocalBatch::new(inner.scope.clone());
            batch.put_intents.push(PendingIntent {
                client_request_id: id.clone(),
                method: command.method().to_owned(),
                payload: command.encode(),
            });
            inner.storage.commit(batch).await?;
            {
                let mut state = inner.state.lock();
                let pending = PendingCommand {
                    client_request_id: id.clone(),
                    method: command.method(),
                    target: command.meta().and_then(|m| m.target.clone()),
                    phase: PendingPhase::Sending,
                    preview,
                };
                Arc::make_mut(&mut state.view.pending).insert(id.clone(), pending);
                state.commands.insert(id.clone(), command.clone());
                inner.publish(&mut state);
            }
            match command.dispatch(inner.client.as_ref()).await {
                Ok(receipt) => {
                    inner.settle(receipt.clone()).await?;
                    Ok(receipt)
                }
                Err(error) if error.is_transport() => {
                    inner.mark_unknown(&id);
                    Inner::reconcile(inner.clone(), id).await
                }
                Err(error) => {
                    inner.forget(&id).await?;
                    Err(error)
                }
            }
        })
    }

    fn mark_unknown(&self, id: &str) {
        let mut state = self.state.lock();
        if let Some(p) = Arc::make_mut(&mut state.view.pending).get_mut(id) {
            p.phase = PendingPhase::Unknown;
        }
        self.publish(&mut state);
    }

    async fn settle(&self, receipt: v1::Receipt) -> Result<(), ClientError> {
        let id = receipt.client_request_id.clone();
        {
            let mut state = self.state.lock();
            let State { view, seen, .. } = &mut *state;
            view.reduce_receipt(receipt, seen);
            state.commands.remove(&id);
            self.publish(&mut state);
        }
        let mut batch = LocalBatch::new(self.scope.clone());
        batch.remove_intents.push(id);
        self.storage.commit(batch).await
    }

    async fn forget(&self, id: &str) -> Result<(), ClientError> {
        {
            let mut state = self.state.lock();
            Arc::make_mut(&mut state.view.pending).remove(id);
            state.commands.remove(id);
            self.publish(&mut state);
        }
        let mut batch = LocalBatch::new(self.scope.clone());
        batch.remove_intents.push(id.to_owned());
        self.storage.commit(batch).await
    }

    /// Follows a committed outcome; only explicit absence permits resending an eligible identical intent.
    fn reconcile(inner: Arc<Self>, id: String) -> Rpc<v1::Receipt> {
        Box::pin(async move {
            let lookup = inner
                .client
                .get_receipt(v1::ReceiptQuery {
                    environment_id: inner.scope.environment_id.clone(),
                    device_id: inner.scope.device_id.clone(),
                    client_request_id: id.clone(),
                })
                .await?;
            match lookup.lookup {
                Some(v1::receipt_lookup::Lookup::Receipt(receipt)) => {
                    inner.settle(receipt.clone()).await?;
                    Ok(receipt)
                }
                Some(v1::receipt_lookup::Lookup::Absent(_)) => {
                    let command = inner.state.lock().commands.get(&id).cloned();
                    match command {
                        Some(command) if command.resend_eligible() => {
                            let receipt = command.dispatch(inner.client.as_ref()).await?;
                            inner.settle(receipt.clone()).await?;
                            Ok(receipt)
                        }
                        _ => Err(ClientError::Transport(format!(
                            "outcome of {id} unknown; held for validation"
                        ))),
                    }
                }
                None => Err(ClientError::IncompatibleProtocol(
                    "empty receipt lookup".into(),
                )),
            }
        })
    }

    async fn open_stream(self: &Arc<Self>) -> Result<(u64, Inbound), ClientError> {
        let (tx, rx) = mpsc::channel(OUTBOUND_CAPACITY);
        let inbound = self.client.sync_events(ReceiverStream::new(rx)).await?;
        let session = {
            let mut link = self.link.lock();
            if link.closed {
                return Err(ClientError::Closed);
            }
            link.session += 1;
            link.outbound = Some(tx);
            link.session
        };
        let frames = {
            let mut state = self.state.lock();
            let frames = state.table.reconnect();
            state.view.connection = ConnectionState::Live;
            self.publish(&mut state);
            frames
        };
        for frame in frames {
            self.send(frame);
        }
        Ok((session, inbound))
    }

    async fn handle_frame(self: &Arc<Self>, frame: v1::ServerFrame) {
        let actions = self.state.lock().table.on_frame(frame);
        for action in actions {
            self.run_action(action).await;
        }
    }

    async fn run_action(self: &Arc<Self>, action: SyncAction) {
        match action {
            SyncAction::LoadSnapshot {
                interest_id,
                generation,
                cut,
            } => {
                let inner = self.clone();
                tokio::spawn(
                    async move { inner.load_snapshot(interest_id, generation, cut).await },
                );
            }
            SyncAction::Apply {
                interest_id,
                generation,
                cursor,
                events,
            } => {
                {
                    let mut state = self.state.lock();
                    if !state.table.is_current(&interest_id, generation) {
                        return;
                    }
                    for event in events {
                        state.apply_event(event);
                    }
                    self.publish(&mut state);
                }
                self.commit_cursor(&interest_id, generation, cursor).await;
            }
            SyncAction::Send(frame) => self.send(*frame),
        }
    }

    /// Persists the applied cursor, then acknowledges if the generation is still current.
    async fn commit_cursor(&self, interest_id: &str, generation: u64, cursor: u64) {
        let epoch = self
            .state
            .lock()
            .table
            .epoch()
            .unwrap_or_default()
            .to_owned();
        let mut batch = LocalBatch::new(self.scope.clone());
        batch.put_cursors.push(AppliedCursor {
            interest_id: interest_id.to_owned(),
            stream_epoch: epoch,
            cursor,
        });
        if self.storage.commit(batch).await.is_err() {
            return;
        }
        let ack = {
            let mut state = self.state.lock();
            let ack = state.table.committed(interest_id, generation, cursor);
            self.publish(&mut state);
            ack
        };
        if let Some(ack) = ack {
            self.send(ack);
        }
    }

    async fn load_snapshot(self: Arc<Self>, interest_id: String, generation: u64, cut: u64) {
        let Some(spec) = self.state.lock().table.spec(&interest_id).cloned() else {
            return;
        };
        let epoch = self.state.lock().table.epoch().map(str::to_owned);
        let loaded = match self.fetch(&spec, cut, epoch).await {
            Ok(loaded) => loaded,
            Err(_) => {
                let frame = self.state.lock().table.rebase(&interest_id);
                if let Some(frame) = frame {
                    self.send(frame);
                }
                return;
            }
        };
        let cursor = {
            let mut state = self.state.lock();
            let (rows, at) = loaded;
            if let Some(epoch) = at.as_ref().map(|c| c.stream_epoch.clone()) {
                state.table.observe_epoch(&epoch);
            }
            let Some(SyncAction::Apply { cursor, events, .. }) =
                state.table.snapshot_installed(&interest_id, generation)
            else {
                return;
            };
            for row in rows {
                match row {
                    Loaded::Change(change) => {
                        let State { view, seen, .. } = &mut *state;
                        view.apply_change(change, seen);
                    }
                    Loaded::Pr(pr) => {
                        let (id, rev) = (rid(&pr.r#ref).to_owned(), rrev(&pr.r#ref));
                        upsert(&mut state.view.prs, &id, rev, pr, |x| rrev(&x.r#ref));
                    }
                    Loaded::Policy(policy) => {
                        let (id, rev) = (rid(&policy.r#ref).to_owned(), rrev(&policy.r#ref));
                        upsert(&mut state.view.policies, &id, rev, policy, |x| {
                            rrev(&x.r#ref)
                        });
                    }
                }
            }
            for event in events {
                state.apply_event(event);
            }
            self.publish(&mut state);
            cursor
        };
        self.commit_cursor(&interest_id, generation, cursor).await;
    }

    async fn fetch(
        &self,
        spec: &InterestSpec,
        cut: u64,
        epoch: Option<String>,
    ) -> Result<(Vec<Loaded>, Option<v1::Cursor>), ClientError> {
        let mut target = spec.target.clone();
        if target.environment_id.is_empty() {
            target.environment_id = self.scope.environment_id.clone();
        }
        let window = |direction: v1::Direction| {
            Some(v1::Window {
                target: Some(target.clone()),
                page: Some(v1::PageRequest {
                    page_size: spec.page_size,
                    page_token: String::new(),
                }),
                at: Some(v1::Cursor {
                    environment_id: target.environment_id.clone(),
                    stream_epoch: epoch.clone().unwrap_or_default(),
                    cursor: cut,
                }),
                anchor_id: None,
                direction: Some(direction as i32),
                filter: spec.filter.clone(),
            })
        };
        let fwd = || window(v1::Direction::Forward);
        let client = &self.client;
        let mut rows = Vec::new();
        let mut at = None;
        let collections: Vec<Collection> = match spec.collection {
            Collection::All => vec![
                Collection::Missions,
                Collection::Waves,
                Collection::Requests,
                Collection::Plan,
                Collection::Prs,
                Collection::Routing,
                Collection::Environments,
                Collection::Recovery,
            ],
            other => vec![other],
        };
        for collection in collections {
            match collection {
                Collection::Missions => {
                    let r = client
                        .list_missions(v1::ListMissionsRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::Mission(x))),
                    );
                }
                Collection::Agents => {
                    let root = target.entity_id.clone().unwrap_or_default();
                    let r = client
                        .list_subtree(v1::ListSubtreeRequest {
                            window: fwd(),
                            root_id: root,
                            min_depth: 0,
                            max_depth: 0,
                        })
                        .await?;
                    at = r.at;
                    rows.extend(r.rows.into_iter().map(|x| Loaded::Change(Change::Agent(x))));
                }
                Collection::Waves => {
                    let r = client
                        .list_waves(v1::ListWavesRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(r.rows.into_iter().map(|x| Loaded::Change(Change::Wave(x))));
                }
                Collection::Queue => {
                    let r = client
                        .list_queue(v1::ListQueueRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::QueueItem(x))),
                    );
                }
                Collection::Transcript => {
                    let r = client
                        .list_transcript(v1::ListTranscriptRequest {
                            window: window(v1::Direction::Backward),
                        })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::TranscriptItem(x))),
                    );
                }
                Collection::Requests => {
                    let r = client
                        .list_requests(v1::ListRequestsRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::OwnerRequest(x))),
                    );
                }
                Collection::Plan => {
                    let r = client
                        .list_nodes(v1::ListNodesRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::PlanNode(x))),
                    );
                    let r = client
                        .list_findings(v1::ListFindingsRequest { window: fwd() })
                        .await?;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::Finding(x))),
                    );
                }
                Collection::Prs => {
                    let r = client
                        .list_prs(v1::ListPrsRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(r.rows.into_iter().map(Loaded::Pr));
                }
                Collection::Routing => {
                    let r = client
                        .list_accounts(v1::ListAccountsRequest {
                            window: fwd(),
                            harness_key: None,
                            pool_key: None,
                        })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::Account(x))),
                    );
                    let r = client
                        .list_pins(v1::ListPinsRequest {
                            window: fwd(),
                            account_key: None,
                            agent_id: None,
                        })
                        .await?;
                    rows.extend(r.rows.into_iter().map(|x| Loaded::Change(Change::Pin(x))));
                    let r = client
                        .list_policies(v1::ListPoliciesRequest { window: fwd() })
                        .await?;
                    rows.extend(r.rows.into_iter().map(Loaded::Policy));
                }
                Collection::Environments => {
                    let r = client
                        .list_environments(v1::ListEnvironmentsRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::Environment(x))),
                    );
                }
                Collection::Recovery => {
                    let r = client
                        .list_recovery_batches(v1::ListRecoveryBatchesRequest { window: fwd() })
                        .await?;
                    at = r.at;
                    rows.extend(
                        r.rows
                            .into_iter()
                            .map(|x| Loaded::Change(Change::RecoveryBatch(x))),
                    );
                }
                Collection::Receipts | Collection::All => {}
            }
        }
        Ok((rows, at))
    }
}

fn backoff(attempt: u32) -> Duration {
    if attempt <= 1 {
        return Duration::ZERO;
    }
    let base = 250u64
        .saturating_mul(1 << attempt.min(8))
        .min(MAX_BACKOFF_MS);
    let jitter = u64::from(attempt).wrapping_mul(7919) % (base / 4 + 1);
    Duration::from_millis(base / 2 + jitter)
}

/// One supervisor per environment: owns retries and immediate wake on explicit Retry or network-up.
async fn supervise(weak: Weak<Inner>) {
    let mut attempt = 0u32;
    loop {
        let Some(inner) = weak.upgrade() else { return };
        if inner.link.lock().closed {
            return;
        }
        inner.set_connection(if attempt == 0 {
            ConnectionState::Connecting
        } else {
            ConnectionState::Reconnecting { attempt }
        });
        match inner.open_stream().await {
            Ok((session, inbound)) => {
                drop(inner);
                read_stream(weak.clone(), session, inbound).await;
                attempt = 1;
            }
            Err(ClientError::Closed) => return,
            Err(_) => attempt += 1,
        }
        let Some(inner) = weak.upgrade() else { return };
        if inner.link.lock().closed {
            return;
        }
        inner.set_connection(ConnectionState::Reconnecting { attempt });
        let delay = backoff(attempt);
        if !delay.is_zero() {
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = inner.wake.notified() => {}
            }
        }
    }
}

/// Dropping the outbound sender (close, Retry) ends the inbound stream, which ends this reader.
async fn read_stream(weak: Weak<Inner>, session: u64, mut inbound: Inbound) {
    while let Some(Ok(frame)) = inbound.next().await {
        let Some(inner) = weak.upgrade() else { return };
        if inner.link.lock().session != session {
            break;
        }
        inner.handle_frame(frame).await;
    }
    if let Some(inner) = weak.upgrade() {
        let mut link = inner.link.lock();
        if link.session == session {
            link.outbound = None;
        }
    }
}
