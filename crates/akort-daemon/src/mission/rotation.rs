//! Lead context rotation: threshold observation, durable fenced intents and their application.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use akort_proto::v1;
use parking_lot::Mutex;
use prost::Message;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use tonic::Status;

use crate::authz::CanonicalRole;
use crate::clock::ts;
use crate::daemon::AkortDaemon;
use crate::error::{Rejection, issue, issue_status, not_found};
use crate::mcp::advisories::{
    ADVISORY_MARKER_PREFIX, DirectWorkCounts, LeadDelegationNudge, SampleSession, UsageSample,
};
use crate::mcp::preamble::{MAX_DELTA_PREAMBLE_TOKENS, estimate_tokens};
use crate::mission::{RestartRotation, restart_in_tx};
use crate::plan_engine::review_gates::{context_window_for, family_of};
use crate::state::{
    ActiveAttempt, AgentMeta, DaemonState, RotationIntent, RotationState, agent_state,
};
use crate::storage::Tx;
use akort_proto::v1::IssueCode;

/// Receives each usage sample's context size from `AdvisoryTracker::record_usage`.
pub trait ContextSink: Send + Sync {
    /// `session` identifies the producing session; only a sample from the live session may arm a rotation.
    fn observe(
        &self,
        agent_id: &str,
        role: CanonicalRole,
        context_tokens: u64,
        session: Option<&SampleSession>,
    );
}

/// The existing lead direct-work telemetry seam; `RotationSink` writes `lead_direct_work_counters`.
pub use crate::mcp::advisories::DirectWorkTelemetry as DirectWorkSink;

pub const ROTATION_ADVISORY_TOKENS: u64 = 160_000;
pub const ROTATION_CAP_TOKENS: u64 = 220_000;
pub const ROTATION_CAP_SMALL_WINDOW_TOKENS: u64 = 190_000;
pub const PERSIST_COALESCE_TOKENS: u64 = 8_000;
/// Header the preamble puts before the first critical entry (`render_delta` in mcp/preamble.rs).
const CRITICAL_ENVELOPE_HEAD: &str = "[DELTA CRITICAL]\n";
/// Longest tool name the preamble's overflow pointer can quote, rounded up.
const OVERFLOW_TOOL_NAME_BOUND_BYTES: usize = 32;
const SEED_LABEL_PREFIX: &str = "rotation_seed:";
const ROTATION_ADVISORY_KIND: &str = "rotation_advisory";
/// Every threshold any route can use; crossing one always persists so the writer evaluates it.
const BAND_EDGES: [u64; 3] = [
    ROTATION_ADVISORY_TOKENS,
    ROTATION_CAP_SMALL_WINDOW_TOKENS,
    ROTATION_CAP_TOKENS,
];

fn rotates(role: CanonicalRole) -> bool {
    matches!(role, CanonicalRole::Lead | CanonicalRole::SubCoordinator)
}

fn band(tokens: u64) -> usize {
    BAND_EDGES.iter().filter(|edge| tokens >= **edge).count()
}

/// Hard cap for the agent's pinned route: 190k for Anthropic or windows of at most 200k, else 220k.
pub fn hard_cap(state: &DaemonState, agent_id: &str) -> u64 {
    let route = state
        .get::<v1::Pin>(agent_id)
        .and_then(|pin| pin.route.clone())
        .unwrap_or_default();
    let (harness, model) = (route.harness_key.as_str(), route.model_key.as_str());
    if family_of(harness, model) == "anthropic" || context_window_for(harness, model) <= 200_000 {
        ROTATION_CAP_SMALL_WINDOW_TOKENS
    } else {
        ROTATION_CAP_TOKENS
    }
}

/// §6.3 durable seed record (`Artifact` + chunk `<id>/0`), keyed by the per-agent rotation_gen: session_gen restarts per session key.
pub fn seed_record_id(agent_id: &str, rotation_gen: u64) -> String {
    format!("rotation-seed:{agent_id}:{rotation_gen}")
}

fn seed_marker_id(agent_id: &str, rotation_gen: u64) -> String {
    format!("{SEED_LABEL_PREFIX}{agent_id}:{rotation_gen}")
}

/// Canonical source identity, stored as the seed record's `source_revision`.
fn source_tag(session: &SampleSession) -> String {
    format!(
        "session:{}:{}:{}:{}",
        hex::encode(&session.harness_key),
        hex::encode(&session.provider_key),
        hex::encode(&session.account_key),
        session.session_gen
    )
}

/// The source session identity an intent was recorded from.
fn intent_source<'a>(state: &'a DaemonState, intent: &RotationIntent) -> Option<&'a str> {
    let record = state.get::<v1::Artifact>(intent.seed_ref.as_deref()?)?;
    Some(record.source_revision.as_str())
}

/// Token budget for a seed so that, with the critical envelope and a worst-case overflow pointer, it
/// always fits the preamble's critical meter and the critical cursor can advance past it.
pub fn seed_budget_tokens() -> usize {
    let tool = "_".repeat(OVERFLOW_TOOL_NAME_BOUND_BYTES);
    let overflow = format!(
        "\n[OVERFLOW] {n} critical, {n} normal more events; read via {tool}/{tool}",
        n = u64::MAX
    );
    MAX_DELTA_PREAMBLE_TOKENS - estimate_tokens(CRITICAL_ENVELOPE_HEAD) - estimate_tokens(&overflow)
}

fn pin_generation(state: &DaemonState, agent_id: &str) -> u64 {
    state
        .get::<v1::Pin>(agent_id)
        .map_or(0, |pin| pin.generation)
}

/// True when `intent`'s turn and pin fences still match the agent's current ones.
fn fences_hold(state: &DaemonState, agent_id: &str, intent: &RotationIntent) -> bool {
    state.internal.agents.get(agent_id).is_some_and(|meta| {
        meta.turn_generation == intent.turn_generation
            && pin_generation(state, agent_id) == intent.pin_generation
    })
}

/// Stopped, terminal or recovery-paused agents neither record nor apply rotations; a restart would revive them.
fn rotation_blocked(state: &DaemonState, agent_id: &str, meta: &AgentMeta) -> bool {
    meta.explicit_stop
        || meta.recovery_paused
        || state.get::<v1::Agent>(agent_id).is_none_or(|agent| {
            matches!(
                agent_state(agent),
                Some(v1::AgentState::Stopped | v1::AgentState::Done | v1::AgentState::Failed)
            )
        })
}

/// The generation the next intent carries (a live Pending intent keeps its own); advisories are one-shot per value.
fn upcoming_gen(intent: Option<&RotationIntent>, live_pending: bool) -> u64 {
    match intent {
        None => 1,
        Some(r) if live_pending => r.rotation_gen,
        Some(r) => r.rotation_gen + 1,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sample {
    tokens: u64,
    session: Option<SampleSession>,
    seq: u64,
}

#[derive(Debug, Clone, Default)]
struct Observation {
    /// Newest sample; a lower seq never replaces it.
    latest: Option<Sample>,
    written: Option<(u64, Option<SampleSession>)>,
    in_flight: bool,
    dirty: bool,
}

/// Daemon-backed `ContextSink` and `DirectWorkSink`.
pub struct RotationSink {
    inner: Arc<SinkInner>,
}

struct SinkInner {
    daemon: Arc<AkortDaemon>,
    seq: AtomicU64,
    observed: Mutex<HashMap<String, Observation>>,
}

impl RotationSink {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self {
            inner: Arc::new(SinkInner {
                daemon,
                seq: AtomicU64::new(0),
                observed: Mutex::new(HashMap::new()),
            }),
        }
    }
}

impl SinkInner {
    /// In-memory gate, never touching the projection; true when the caller must start the agent's single drain.
    /// A session change, an 8k token move or a threshold-band crossing makes a sample due.
    fn admit(&self, agent_id: &str, sample: Sample) -> bool {
        let mut observed = self.observed.lock();
        let obs = observed.entry(agent_id.to_owned()).or_default();
        if obs
            .latest
            .as_ref()
            .is_some_and(|newest| newest.seq > sample.seq)
        {
            return false;
        }
        let due = match &obs.written {
            None => true,
            Some((tokens, session)) => {
                *session != sample.session
                    || tokens.abs_diff(sample.tokens) >= PERSIST_COALESCE_TOKENS
                    || band(*tokens) != band(sample.tokens)
            }
        };
        if due {
            obs.written = Some((sample.tokens, sample.session.clone()));
        }
        obs.latest = Some(sample);
        if !due {
            return false;
        }
        if obs.in_flight {
            obs.dirty = true;
            return false;
        }
        obs.in_flight = true;
        true
    }

    /// The agent's only in-flight writer: evaluates the newest sample under the writer until none is queued.
    async fn drain(self: Arc<Self>, mut slot: DrainSlot) {
        let agent_id = slot.agent_id.clone();
        let mut next = self.take_latest(&agent_id);
        while let Some(sample) = next {
            let agent = agent_id.clone();
            let result = self
                .daemon
                .host(move |tx| observe_in_tx(tx, &agent, sample.tokens, sample.session.as_ref()))
                .await
                .and_then(|r| r.map_err(issue_status));
            if let Err(status) = &result {
                tracing::warn!(%agent_id, %status, "rotation observation failed");
            }
            let mut observed = self.observed.lock();
            let Some(obs) = observed.get_mut(&agent_id) else {
                return;
            };
            if result.is_err() {
                obs.written = None;
            }
            // Released under the same lock as the dirty check, so no admitted sample is orphaned.
            if !obs.dirty {
                obs.in_flight = false;
                slot.released = true;
                return;
            }
            obs.dirty = false;
            next = obs.latest.clone();
        }
    }

    fn take_latest(&self, agent_id: &str) -> Option<Sample> {
        let mut observed = self.observed.lock();
        let obs = observed.get_mut(agent_id)?;
        obs.dirty = false;
        obs.latest.clone()
    }

    async fn record_direct_work(
        &self,
        nudge: LeadDelegationNudge,
        counts: DirectWorkCounts,
    ) -> Result<(), Status> {
        self.daemon
            .host(move |tx| record_direct_work_in_tx(tx, &nudge, counts))
            .await
            .and_then(|r| r.map_err(issue_status))
    }
}

/// Owns an agent's drain slot from admission on; dropping it unreleased (a future that never ran or was
/// cancelled) frees the slot and re-arms the next sample, so the agent is never wedged.
struct DrainSlot {
    inner: Arc<SinkInner>,
    agent_id: String,
    released: bool,
}

impl Drop for DrainSlot {
    fn drop(&mut self) {
        if !self.released
            && let Some(obs) = self.inner.observed.lock().get_mut(&self.agent_id)
        {
            obs.in_flight = false;
            obs.written = None;
        }
    }
}

/// Runs a sink write off the caller's thread; the sinks are called synchronously from the tracker.
/// Outside a runtime the write is dropped rather than run inline: the callback must never block on I/O,
/// and a dropped context sample is re-armed (its slot guard resets `written`) so the next sample retries.
fn spawn_write<T>(
    what: &'static str,
    write: impl Future<Output = Result<T, Status>> + Send + 'static,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::warn!(
            what,
            "rotation sink called outside a tokio runtime; sample dropped"
        );
        return;
    };
    handle.spawn(async move {
        if let Err(status) = write.await {
            tracing::warn!(what, %status, "rotation sink write failed");
        }
    });
}

impl ContextSink for RotationSink {
    fn observe(
        &self,
        agent_id: &str,
        _role: CanonicalRole,
        context_tokens: u64,
        session: Option<&SampleSession>,
    ) {
        let sample = Sample {
            tokens: context_tokens,
            session: session.cloned(),
            seq: self.inner.seq.fetch_add(1, Ordering::Relaxed) + 1,
        };
        if !self.inner.admit(agent_id, sample) {
            return;
        }
        let slot = DrainSlot {
            inner: Arc::clone(&self.inner),
            agent_id: agent_id.to_owned(),
            released: false,
        };
        let inner = Arc::clone(&self.inner);
        spawn_write("context_tokens", async move {
            inner.drain(slot).await;
            Ok(())
        });
    }
}

impl DirectWorkSink for RotationSink {
    fn lead_direct_work(&self, nudge: &LeadDelegationNudge, counts: DirectWorkCounts) {
        let inner = Arc::clone(&self.inner);
        let nudge = nudge.clone();
        spawn_write("lead_direct_work", async move {
            inner.record_direct_work(nudge, counts).await
        });
    }
}

/// What one persisted observation decided, for callers and tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ObserveOutcome {
    pub advised_gen: Option<u64>,
    pub recorded: Option<RotationIntent>,
}

/// Full identity of the agent's live (non-closed) session row; `None` without exactly one.
pub fn live_session(tx: &Tx, agent_id: &str) -> Option<SampleSession> {
    let handle = crate::harness::session_store::live_session(tx, agent_id).ok()??;
    Some(SampleSession {
        harness_key: handle.key.harness_key,
        provider_key: handle.key.provider_key,
        account_key: handle.key.account_key,
        session_gen: u64::try_from(handle.session_gen).ok()?,
    })
}

/// The sink's path: stores `last_context_tokens` and writes the advisory, but never arms an intent; a sample
/// carries no turn, so arming belongs inside the settle transaction (Wave 4).
pub fn observe_in_tx(
    tx: &mut Tx,
    agent_id: &str,
    tokens: u64,
    session: Option<&SampleSession>,
) -> Result<ObserveOutcome, Rejection> {
    observe(tx, agent_id, tokens, session, false)
}

/// Unfenced arming primitive for the Wave 4 settle-transaction state machine and `apply_rotation` tests; no
/// production caller, since it fences on whatever turn is current.
pub fn arm_rotation_in_tx(
    tx: &mut Tx,
    agent_id: &str,
    tokens: u64,
    session: Option<&SampleSession>,
) -> Result<ObserveOutcome, Rejection> {
    observe(tx, agent_id, tokens, session, true)
}

/// For leads and sub-coordinators, evaluates the thresholds only for a sample whose full session identity is the
/// live session, so a queued sample of any other session never advises or arms.
fn observe(
    tx: &mut Tx,
    agent_id: &str,
    tokens: u64,
    session: Option<&SampleSession>,
    arm: bool,
) -> Result<ObserveOutcome, Rejection> {
    let Some(meta) = tx.internal_ref().agents.get(agent_id).cloned() else {
        return Ok(ObserveOutcome::default());
    };
    let role = tx
        .get::<v1::Agent>(agent_id)
        .and_then(|agent| CanonicalRole::parse(&agent.role_key));
    if meta.last_context_tokens != tokens
        && let Some(meta) = tx.internal().agents.get_mut(agent_id)
    {
        meta.last_context_tokens = tokens;
    }
    let mut outcome = ObserveOutcome::default();
    if !role.is_some_and(rotates)
        || tokens < ROTATION_ADVISORY_TOKENS
        || rotation_blocked(tx.state(), agent_id, &meta)
    {
        return Ok(outcome);
    }
    let Some(source) =
        session.and_then(|sample| live_session(tx, agent_id).filter(|live| live == sample))
    else {
        return Ok(outcome);
    };
    let tag = source_tag(&source);
    let latest = meta.rotation.as_ref();
    let from_this_session =
        latest.is_some_and(|r| intent_source(tx.state(), r) == Some(tag.as_str()));
    if from_this_session && latest.is_some_and(|r| r.state.is_closed()) {
        return Ok(outcome);
    }
    let cap = hard_cap(tx.state(), agent_id);
    let live_pending = from_this_session
        && latest.is_some_and(|r| {
            r.state == RotationState::Pending && fences_hold(tx.state(), agent_id, r)
        });
    let rotation_gen = upcoming_gen(latest, live_pending);
    if write_rotation_advisory(tx, agent_id, rotation_gen, tokens, cap) {
        outcome.advised_gen = Some(rotation_gen);
    }
    if arm && tokens >= cap && !live_pending {
        outcome.recorded = Some(record_rotation_intent(tx, agent_id, tokens, &source)?);
    }
    Ok(outcome)
}

/// Writes the one-shot normal-stream advisory for `rotation_gen` into the agent's own thread.
fn write_rotation_advisory(
    tx: &mut Tx,
    agent_id: &str,
    rotation_gen: u64,
    tokens: u64,
    cap: u64,
) -> bool {
    let marker_id =
        format!("{ADVISORY_MARKER_PREFIX}{ROTATION_ADVISORY_KIND}:{agent_id}:{rotation_gen}");
    if tx.get::<v1::TranscriptItem>(&marker_id).is_some() {
        return false;
    }
    let Some(agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return false;
    };
    let turn_id = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .map(|meta| meta.turn_id.clone())
        .unwrap_or_default();
    let ordinal = next_ordinal(tx, &agent.thread_id);
    tx.put(v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &marker_id, 1)),
        thread_id: agent.thread_id,
        turn_id,
        wave_id: agent.wave_id.unwrap_or_default(),
        ordinal,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Marker(v1::MarkerNotice {
            marker_id: marker_id.clone(),
            label: format!(
                "Advisory: context at {}k tokens; this session rotates to a fresh one at {}k once the turn settles. Record locked decisions and open criteria with scope_manage now; the seed carries only the ledger.",
                tokens / 1_000,
                cap / 1_000
            ),
        })),
    });
    true
}

fn next_ordinal(tx: &Tx, thread_id: &str) -> u64 {
    tx.rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0)
        + 1
}

/// Records a Pending intent from the already validated live `source` session, fenced on the current turn and
/// pin generations; the seed record carries the source identity that `apply_rotation_in_tx` re-checks.
fn record_rotation_intent(
    tx: &mut Tx,
    agent_id: &str,
    observed_tokens: u64,
    source: &SampleSession,
) -> Result<RotationIntent, Rejection> {
    let meta = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    if rotation_blocked(tx.state(), agent_id, &meta) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let previous = meta.rotation.as_ref();
    let rotation_gen = previous.map_or(0, |r| r.rotation_gen) + 1;
    let target_session_gen = source.session_gen + 1;
    let seed = render_seed(tx, &meta.mission_id, agent_id, rotation_gen)?;
    let record_id = seed_record_id(agent_id, rotation_gen);
    tx.put(v1::Artifact {
        r#ref: Some(tx.make_ref("artifacts", &record_id, 1)),
        source_revision: source_tag(source),
        digest: hex::encode(Sha256::digest(seed.as_bytes())),
        media_type: "text/markdown".into(),
        size_bytes: seed.len() as u64,
        author_id: agent_id.to_owned(),
    });
    tx.put(v1::Chunk {
        r#ref: Some(tx.make_ref("chunks", &format!("{record_id}/0"), 1)),
        ordinal: 0,
        digest: hex::encode(Sha256::digest(seed.as_bytes())),
        data: seed.into_bytes(),
    });
    let intent = RotationIntent {
        rotation_gen,
        target_session_gen,
        seed_ref: Some(record_id),
        observed_tokens,
        turn_generation: meta.turn_generation,
        pin_generation: pin_generation(tx.state(), agent_id),
        state: RotationState::Pending,
    };
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.rotation = Some(intent.clone());
    }
    Ok(intent)
}

fn load_scope(
    tx: &Tx,
    mission_id: &str,
    agent_id: &str,
) -> Result<Option<v1::LeadScope>, Rejection> {
    let body: Option<Vec<u8>> = tx
        .sql
        .query_row(
            "SELECT body FROM scope_ledgers WHERE mission_id = ?1 AND agent_id = ?2",
            params![mission_id, agent_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_failed)?;
    body.map(|bytes| {
        v1::LeadScope::decode(bytes.as_slice()).map_err(|_| issue(IssueCode::InvalidArgument))
    })
    .transpose()
}

/// Seed text (objective, locked decisions, open criteria) within `seed_budget_tokens`, else a pointer.
fn render_seed(
    tx: &Tx,
    mission_id: &str,
    agent_id: &str,
    rotation_gen: u64,
) -> Result<String, Rejection> {
    Ok(seed_text(
        rotation_gen,
        load_scope(tx, mission_id, agent_id)?.as_ref(),
    ))
}

fn seed_text(rotation_gen: u64, scope: Option<&v1::LeadScope>) -> String {
    let header = format!(
        "Rotation seed (gen {rotation_gen}): this is a fresh session after a context rotation; your agent, children, waves and locks are unchanged."
    );
    let pointer =
        format!("{header}\nReload your scope with scope_manage(action=\"get\") before continuing.");
    let Some(scope) = scope else {
        return pointer;
    };
    let mut seed = format!("{header}\nObjective: {}", scope.objective);
    if !scope.locked_decisions.is_empty() {
        seed.push_str("\nLocked decisions:");
        for decision in &scope.locked_decisions {
            seed.push_str("\n- ");
            seed.push_str(&decision.text);
        }
    }
    let open: Vec<_> = scope
        .criteria
        .iter()
        .filter(|c| c.state.unwrap_or_default() == v1::ScopeCriterionState::Open as i32)
        .collect();
    if !open.is_empty() {
        seed.push_str("\nOpen criteria:");
        for criterion in open {
            seed.push_str(&format!("\n- {}: {}", criterion.id, criterion.description));
        }
    }
    if estimate_tokens(&seed) > seed_budget_tokens() {
        pointer
    } else {
        seed
    }
}

/// Critical preamble line for a `rotation_seed:<gen>` transcript marker.
pub fn seed_line(state: &DaemonState, item: &v1::TranscriptItem) -> Option<String> {
    let Some(v1::transcript_item::Body::Marker(marker)) = &item.body else {
        return None;
    };
    let rotation_gen: u64 = marker.label.strip_prefix(SEED_LABEL_PREFIX)?.parse().ok()?;
    let (agent_id, marker_gen) = marker
        .marker_id
        .strip_prefix(SEED_LABEL_PREFIX)?
        .rsplit_once(':')?;
    if marker_gen.parse::<u64>().ok()? != rotation_gen {
        return None;
    }
    let record_id = seed_record_id(agent_id, rotation_gen);
    let chunk = state.get::<v1::Chunk>(&format!("{record_id}/0"))?;
    String::from_utf8(chunk.data.clone()).ok()
}

/// Applies the matching Pending intent: COMPACT restart plus a pointer-only seed marker; Applied replays no-op.
pub fn apply_rotation_in_tx(
    tx: &mut Tx,
    agent_id: &str,
    rotation_gen: u64,
) -> Result<bool, Rejection> {
    let meta = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let intent = meta.rotation.clone().ok_or_else(not_found)?;
    if intent.rotation_gen != rotation_gen {
        return Err(issue(IssueCode::StaleTurn));
    }
    if intent.state.is_closed() {
        return Ok(false);
    }
    if rotation_blocked(tx.state(), agent_id, &meta) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let source = intent_source(tx.state(), &intent).ok_or_else(not_found)?;
    let live = live_session(tx, agent_id).map(|live| source_tag(&live));
    if !fences_hold(tx.state(), agent_id, &intent) || live.as_deref() != Some(source) {
        return Err(issue(IssueCode::StaleTurn));
    }
    if !meta.turn_settled {
        return Err(issue(IssueCode::GateBlocked));
    }
    let seed_ref = intent.seed_ref.clone().ok_or_else(not_found)?;
    restart_in_tx(
        tx,
        agent_id.to_owned(),
        v1::ContextPolicy::Compact,
        Some(RestartRotation {
            rotation_gen,
            target_session_gen: intent.target_session_gen,
            seed_ref,
            retry: 0,
        }),
        None,
    )?;
    let agent = tx
        .get::<v1::Agent>(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let turn_id = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .map(|meta| meta.turn_id.clone())
        .unwrap_or_default();
    let item_id = format!("rotation-seed-marker:{agent_id}:{rotation_gen}");
    let ordinal = next_ordinal(tx, &agent.thread_id);
    tx.put(v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &item_id, 1)),
        thread_id: agent.thread_id,
        turn_id,
        wave_id: agent.wave_id.unwrap_or_default(),
        ordinal,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Marker(v1::MarkerNotice {
            marker_id: seed_marker_id(agent_id, rotation_gen),
            label: format!("{SEED_LABEL_PREFIX}{rotation_gen}"),
        })),
    });
    if let Some(rotation) = tx
        .internal()
        .agents
        .get_mut(agent_id)
        .and_then(|meta| meta.rotation.as_mut())
    {
        rotation.state = RotationState::Applied;
    }
    Ok(true)
}

/// What `try_apply_in_tx` did with the matching intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    AlreadyClosed,
    /// A read-only pre-check refused the apply; the settle and the Pending intent are kept.
    Deferred,
}

/// Arms a fenced Pending intent inside the settle tx from the settled attempt and its own usage `sample`;
/// `settled.pin_generation` is the pin captured at reservation, so a route change mid-settle never arms the new pin. Stub: L3 implements it.
pub fn arm_on_settle_in_tx(
    _tx: &mut Tx,
    _agent_id: &str,
    _settled: &ActiveAttempt,
    _sample: Option<&UsageSample>,
) -> Result<Option<RotationIntent>, Rejection> {
    Ok(None)
}

/// Applies the matching intent, returning `Deferred` instead of an error when the apply is refused. Stub: always `Deferred`
/// with no side effects until L3 supplies the read-only pre-check.
pub fn try_apply_in_tx(
    _tx: &mut Tx,
    _agent_id: &str,
    _rotation_gen: u64,
) -> Result<ApplyOutcome, Rejection> {
    Ok(ApplyOutcome::Deferred)
}

fn sql_failed(err: rusqlite::Error) -> Rejection {
    tracing::error!(%err, "rotation sql failed");
    issue(IssueCode::Unsupported)
}

/// Upserts one `lead_direct_work_counters` crossing.
fn record_direct_work_in_tx(
    tx: &mut Tx,
    nudge: &LeadDelegationNudge,
    counts: DirectWorkCounts,
) -> Result<(), Rejection> {
    let Some(mission_id) = tx
        .internal_ref()
        .agents
        .get(&nudge.agent_id)
        .map(|meta| meta.mission_id.clone())
    else {
        return Ok(());
    };
    tx.sql
        .execute(
            "INSERT INTO lead_direct_work_counters (agent_id, mission_id, threshold, crossings, edited_files, changed_loc, last_crossed_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6)
             ON CONFLICT (agent_id, threshold) DO UPDATE SET
               crossings = crossings + 1, mission_id = excluded.mission_id, edited_files = excluded.edited_files,
               changed_loc = excluded.changed_loc, last_crossed_at = excluded.last_crossed_at",
            params![
                nudge.agent_id,
                mission_id,
                nudge.threshold.as_str(),
                i64::try_from(counts.edited_files).unwrap_or(i64::MAX),
                i64::try_from(counts.changed_loc).unwrap_or(i64::MAX),
                tx.now.to_rfc3339()
            ],
        )
        .map_err(sql_failed)?;
    Ok(())
}

impl AkortDaemon {
    /// Applies a Pending rotation intent once the turn settled (harness hook H3).
    pub async fn apply_rotation(&self, agent_id: &str, rotation_gen: u64) -> Result<(), Status> {
        let agent = agent_id.to_owned();
        self.host(move |tx| apply_rotation_in_tx(tx, &agent, rotation_gen))
            .await?
            .map(|_| ())
            .map_err(issue_status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::daemon::DaemonConfig;
    use crate::fixture::at;
    use crate::harness::session_store::test_support::TempDir;
    use crate::mcp::advisories::DirectWorkThreshold;
    use crate::state::AgentMeta;

    const LEAD: &str = "agent-rot-lead";
    const CHILD: &str = "agent-rot-child";
    const THREAD: &str = "thread-rot-lead";
    const MISSION: &str = "mission-rot";
    const WAVE: &str = "wave-rot";
    const LOCK: &str = "lock-rot";

    async fn setup(objective: &str) -> (TempDir, Arc<AkortDaemon>) {
        let dir = TempDir::new("rotation");
        let daemon = AkortDaemon::open(
            DaemonConfig::new(&dir.0).with_clock(Arc::new(ManualClock::new(at(10, 50)))),
        )
        .unwrap();
        let objective = objective.to_owned();
        daemon
            .host(move |tx| {
                tx.put(v1::Mission {
                    r#ref: Some(tx.make_ref("missions", MISSION, 1)),
                    ..Default::default()
                });
                for (id, parent, thread, role) in [
                    (LEAD, "agent-rot-root", THREAD, "lead"),
                    (CHILD, LEAD, "thread-rot-child", "implementer"),
                ] {
                    tx.put(v1::Agent {
                        r#ref: Some(tx.make_ref("agents", id, 1)),
                        parent_id: Some(parent.into()),
                        thread_id: thread.into(),
                        role_key: role.into(),
                        state: Some(v1::AgentState::Running as i32),
                        child_count: u64::from(id == LEAD),
                        wave_id: Some(WAVE.into()),
                        ..Default::default()
                    });
                    tx.internal().agents.insert(
                        id.into(),
                        AgentMeta {
                            mission_id: MISSION.into(),
                            turn_id: format!("turn-{id}"),
                            ..Default::default()
                        },
                    );
                }
                tx.put(v1::Pin {
                    r#ref: Some(tx.make_ref("pins", LEAD, 1)),
                    agent_id: LEAD.into(),
                    route: Some(v1::RouteTarget {
                        harness_key: "claude".into(),
                        model_key: "opus".into(),
                        ..Default::default()
                    }),
                    account_key: "acct".into(),
                    generation: 3,
                    ..Default::default()
                });
                tx.put(v1::FileLock {
                    r#ref: Some(tx.make_ref("file_locks", LOCK, 1)),
                    canonical_path: "src/lib.rs".into(),
                    holder_lane_id: LEAD.into(),
                    ownership_version: 4,
                    ..Default::default()
                });
                tx.sql
                    .execute(
                        "INSERT INTO session_handles (agent_id, harness_key, provider_key, account_key, state, session_gen)
                         VALUES (?1, 'claude', 'anthropic', 'acct', 'warm', 2)",
                        params![LEAD],
                    )
                    .unwrap();
                let scope = ledger(objective);
                tx.sql
                    .execute(
                        "INSERT INTO scope_ledgers (mission_id, agent_id, revision, body, updated_at) VALUES (?1, ?2, 1, ?3, 'now')",
                        params![MISSION, LEAD, scope.encode_to_vec()],
                    )
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        (dir, daemon)
    }

    fn ledger(objective: String) -> v1::LeadScope {
        v1::LeadScope {
            mission_id: MISSION.into(),
            agent_id: LEAD.into(),
            objective,
            locked_decisions: vec![v1::LockedDecision {
                text: "keep the wire additive".into(),
                adr_ref: None,
            }],
            criteria: vec![
                v1::ScopeCriterion {
                    id: "c-open".into(),
                    description: "rotation applies".into(),
                    ..Default::default()
                },
                v1::ScopeCriterion {
                    id: "c-done".into(),
                    description: "already verified".into(),
                    state: Some(v1::ScopeCriterionState::Verified as i32),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    const LIVE_SESSION: u64 = 2;

    const ACCOUNT_A: &str = "acct";
    const ACCOUNT_B: &str = "acct-b";

    fn session_on(account: &str, session_gen: u64) -> SampleSession {
        SampleSession {
            harness_key: "claude".into(),
            provider_key: "anthropic".into(),
            account_key: account.into(),
            session_gen,
        }
    }

    async fn observe_from(
        daemon: &AkortDaemon,
        tokens: u64,
        session: Option<SampleSession>,
    ) -> ObserveOutcome {
        daemon
            .host(move |tx| arm_rotation_in_tx(tx, LEAD, tokens, session.as_ref()))
            .await
            .unwrap()
            .unwrap()
    }

    /// Samples on account A at `session_gen`.
    async fn observe_agent(
        daemon: &AkortDaemon,
        agent: &'static str,
        tokens: u64,
        session_gen: Option<u64>,
    ) -> ObserveOutcome {
        let session = session_gen.map(|gen_| session_on(ACCOUNT_A, gen_));
        daemon
            .host(move |tx| arm_rotation_in_tx(tx, agent, tokens, session.as_ref()))
            .await
            .unwrap()
            .unwrap()
    }

    /// Repins the lead to account B (pin generation 4) with a warm B session at `session_gen`.
    async fn repin_to_b(daemon: &AkortDaemon, session_gen: u64) {
        daemon
            .host(move |tx| {
                let mut pin = tx.get::<v1::Pin>(LEAD).cloned().unwrap();
                pin.account_key = ACCOUNT_B.into();
                pin.generation = 4;
                tx.put(pin);
                tx.sql
                    .execute(
                        "INSERT INTO session_handles (agent_id, harness_key, provider_key, account_key, state, session_gen)
                         VALUES (?1, 'claude', 'anthropic', ?2, 'warm', ?3)",
                        params![LEAD, ACCOUNT_B, session_gen as i64],
                    )
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
    }

    async fn observe(daemon: &AkortDaemon, tokens: u64) -> ObserveOutcome {
        observe_agent(daemon, LEAD, tokens, Some(LIVE_SESSION)).await
    }

    async fn set_live_session(daemon: &AkortDaemon, session_gen: u64) {
        daemon
            .host(move |tx| {
                tx.sql
                    .execute(
                        "UPDATE session_handles SET session_gen = ?2 WHERE agent_id = ?1 AND account_key = ?3",
                        params![LEAD, session_gen as i64, ACCOUNT_A],
                    )
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
    }

    fn sample(tokens: u64, session_gen: Option<u64>, seq: u64) -> Sample {
        Sample {
            tokens,
            session: session_gen.map(|gen_| session_on(ACCOUNT_A, gen_)),
            seq,
        }
    }

    fn quiet(outcome: &ObserveOutcome) -> bool {
        outcome.advised_gen.is_none() && outcome.recorded.is_none()
    }

    async fn apply(daemon: &AkortDaemon, rotation_gen: u64) -> Result<bool, Option<IssueCode>> {
        daemon
            .host(move |tx| apply_rotation_in_tx(tx, LEAD, rotation_gen))
            .await
            .unwrap()
            .map_err(|r| r.code())
    }

    async fn edit_meta(daemon: &AkortDaemon, edit: impl FnOnce(&mut AgentMeta) + Send + 'static) {
        daemon
            .host(move |tx| {
                edit(tx.internal().agents.get_mut(LEAD).unwrap());
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
    }

    fn meta(daemon: &AkortDaemon) -> AgentMeta {
        daemon.read(|s| s.internal.agents.get(LEAD).cloned().unwrap())
    }

    fn markers(daemon: &AkortDaemon) -> Vec<v1::TranscriptItem> {
        daemon.read(|s| {
            let mut items: Vec<_> = s
                .rows::<v1::TranscriptItem>()
                .values()
                .filter(|i| i.thread_id == THREAD)
                .cloned()
                .collect();
            items.sort_by_key(|i| i.ordinal);
            items
        })
    }

    fn label(item: &v1::TranscriptItem) -> &str {
        match &item.body {
            Some(v1::transcript_item::Body::Marker(m)) => &m.label,
            _ => "",
        }
    }

    fn advisories(daemon: &AkortDaemon) -> usize {
        markers(daemon)
            .iter()
            .filter(|i| matches!(&i.body, Some(v1::transcript_item::Body::Marker(m)) if m.marker_id.starts_with(ADVISORY_MARKER_PREFIX)))
            .count()
    }

    fn observation(sink: &RotationSink, agent: &str) -> Observation {
        sink.inner.observed.lock().get(agent).cloned().unwrap()
    }

    fn release(sink: &RotationSink, agent: &str) {
        sink.inner.observed.lock().get_mut(agent).unwrap().in_flight = false;
    }

    fn slot(sink: &RotationSink, agent: &str) -> DrainSlot {
        DrainSlot {
            inner: Arc::clone(&sink.inner),
            agent_id: agent.to_owned(),
            released: false,
        }
    }

    async fn drain(sink: &RotationSink, agent: &str) {
        Arc::clone(&sink.inner).drain(slot(sink, agent)).await;
    }

    #[test]
    fn coalesces_to_one_write_per_8k_except_threshold_bands_and_session_changes() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (_dir, daemon) = rt.block_on(setup("ship"));
        let sink = RotationSink::new(daemon.clone());
        let mut seq = 0;
        let mut admit = |tokens, session_gen| {
            seq += 1;
            let due = sink.inner.admit(LEAD, sample(tokens, session_gen, seq));
            release(&sink, LEAD);
            due
        };
        let steps = [
            (100_000, true),
            (107_999, false),
            (108_000, true),
            (159_000, true),
            (159_999, false),
            (160_000, true),
            (165_000, false),
            (190_000, true),
            (195_000, false),
            (212_100, true),
            (219_999, false),
            (220_000, true),
            (227_999, false),
        ];
        for (tokens, due) in steps {
            assert_eq!(admit(tokens, Some(2)), due, "sample {tokens}");
        }
        assert!(
            !admit(222_000, Some(2)),
            "no writer tx per sample above the cap"
        );
        assert!(
            admit(222_100, Some(3)),
            "a session change is always evaluated"
        );
        assert!(admit(222_200, None), "so is losing the session identity");
        daemon.shutdown();
    }

    #[test]
    fn an_older_sample_arriving_after_a_newer_one_never_wins() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (_dir, daemon) = rt.block_on(setup("ship"));
        let sink = RotationSink::new(daemon.clone());
        assert!(sink.inner.admit(LEAD, sample(196_000, Some(3), 2)));
        assert!(
            !sink.inner.admit(LEAD, sample(120_000, Some(2), 1)),
            "older callback resumes late"
        );
        assert_eq!(
            observation(&sink, LEAD).latest,
            Some(sample(196_000, Some(3), 2))
        );
        assert!(
            !sink.inner.admit(LEAD, sample(205_000, Some(3), 3)),
            "one drain in flight"
        );
        let obs = observation(&sink, LEAD);
        assert!(obs.in_flight && obs.dirty);
        assert_eq!(obs.latest, Some(sample(205_000, Some(3), 3)));
        daemon.shutdown();
    }

    #[tokio::test]
    async fn drain_evaluates_the_newest_sample_under_the_writer() {
        let (_dir, daemon) = setup("ship").await;
        let sink = RotationSink::new(daemon.clone());
        assert!(sink.inner.admit(LEAD, sample(120_000, Some(2), 1)));
        assert!(!sink.inner.admit(LEAD, sample(140_000, Some(2), 2)));
        drain(&sink, LEAD).await;
        assert_eq!(meta(&daemon).last_context_tokens, 140_000);
        let obs = observation(&sink, LEAD);
        assert!(!obs.in_flight && !obs.dirty);

        assert!(sink.inner.admit(LEAD, sample(195_000, Some(2), 3)));
        drain(&sink, LEAD).await;
        assert_eq!(meta(&daemon).last_context_tokens, 195_000);
        assert_eq!(advisories(&daemon), 1, "the drain advises");
        assert_eq!(meta(&daemon).rotation, None, "and never arms");
        daemon.shutdown();
    }

    #[test]
    fn a_slot_whose_drain_never_runs_is_released_and_rearmed() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (_dir, daemon) = rt.block_on(setup("ship"));
        let sink = RotationSink::new(daemon.clone());
        sink.observe(
            LEAD,
            CanonicalRole::Lead,
            100_000,
            Some(&session_on(ACCOUNT_A, 2)),
        );
        assert!(observation(&sink, LEAD).latest.is_some());
        assert!(
            !observation(&sink, LEAD).in_flight,
            "outside a runtime the spawn is refused and the slot guard frees the agent"
        );
        assert_eq!(observation(&sink, LEAD).written, None);
        assert!(
            sink.inner.admit(LEAD, sample(100_500, Some(2), 99)),
            "the next sample is due again"
        );
        drop(slot(&sink, LEAD));
        assert!(!observation(&sink, LEAD).in_flight);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn a_queued_sample_from_before_a_fresh_restart_never_arms_the_fresh_session() {
        let (_dir, daemon) = setup("ship").await;
        daemon
            .host(|tx| {
                restart_in_tx(tx, LEAD.into(), v1::ContextPolicy::Fresh, None, None).map(|_| ())
            })
            .await
            .unwrap()
            .unwrap();
        set_live_session(&daemon, 3).await;
        let late = observe_agent(&daemon, LEAD, 195_000, Some(2)).await;
        assert!(quiet(&late), "old session's queued 195k sample");
        assert_eq!(
            meta(&daemon).last_context_tokens,
            195_000,
            "tokens still persist"
        );
        assert_eq!(meta(&daemon).rotation, None);

        let fresh = observe_agent(&daemon, LEAD, 190_000, Some(3)).await;
        assert_eq!(
            fresh.recorded.unwrap().target_session_gen,
            4,
            "the live session arms at 190k"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn an_intent_recorded_before_the_session_moved_is_never_applied_to_the_new_one() {
        let (_dir, daemon) = setup("ship").await;
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        set_live_session(&daemon, 3).await;
        let before = markers(&daemon);
        assert_eq!(apply(&daemon, 1).await, Err(Some(IssueCode::StaleTurn)));
        assert_eq!(markers(&daemon), before, "the new session is not restarted");
        assert_eq!(
            meta(&daemon).rotation.unwrap().state,
            RotationState::Pending
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn a_sample_without_session_identity_persists_tokens_only() {
        let (_dir, daemon) = setup("ship").await;
        let outcome = observe_agent(&daemon, LEAD, 230_000, None).await;
        assert!(quiet(&outcome));
        assert_eq!(meta(&daemon).last_context_tokens, 230_000);
        assert_eq!(meta(&daemon).rotation, None);
        assert_eq!(advisories(&daemon), 0);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn the_replaced_session_cannot_arm_again_after_an_applied_rotation() {
        let (_dir, daemon) = setup("ship").await;
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();
        assert!(
            quiet(&observe(&daemon, 200_000).await),
            "session 2 was rotated away even though its row has not moved yet"
        );
        assert_eq!(meta(&daemon).rotation.unwrap().rotation_gen, 1);
        set_live_session(&daemon, 3).await;
        let next = observe_agent(&daemon, LEAD, 191_000, Some(3)).await;
        assert_eq!(next.advised_gen, Some(2));
        assert_eq!(next.recorded.unwrap().rotation_gen, 2);
        daemon.shutdown();
    }

    #[test]
    fn observe_never_waits_on_the_projection_lock() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (_dir, daemon) = rt.block_on(setup("ship"));
        let sink = Arc::new(RotationSink::new(daemon.clone()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer = {
            let daemon = daemon.clone();
            rt.spawn(async move {
                daemon
                    .host(move |_tx| {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    })
                    .await
            })
        };
        entered_rx.recv().unwrap();
        let reader = {
            let daemon = daemon.clone();
            std::thread::spawn(move || daemon.read(|_| ()))
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let observer = {
            let sink = Arc::clone(&sink);
            let handle = rt.handle().clone();
            std::thread::spawn(move || {
                let _enter = handle.enter();
                sink.observe(
                    LEAD,
                    CanonicalRole::Lead,
                    195_000,
                    Some(&session_on(ACCOUNT_A, 2)),
                );
                done_tx.send(()).unwrap();
            })
        };
        let observed = done_rx.recv_timeout(std::time::Duration::from_secs(5));
        let reader_blocked = !reader.is_finished();
        release_tx.send(()).unwrap();
        rt.block_on(writer).unwrap().unwrap().unwrap();
        reader.join().unwrap();
        observer.join().unwrap();
        assert!(
            reader_blocked,
            "control: a projection read waits while the writer holds the state"
        );
        assert!(
            observed.is_ok(),
            "observe returned while the writer held the state"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn direct_work_counters_take_the_latest_totals() {
        let (_dir, daemon) = setup("ship").await;
        let sink = RotationSink::new(daemon.clone());
        for (edited_files, changed_loc) in [(3, 12), (5, 90)] {
            sink.inner
                .record_direct_work(
                    LeadDelegationNudge {
                        agent_id: LEAD.into(),
                        threshold: DirectWorkThreshold::FileEdits,
                    },
                    DirectWorkCounts {
                        edited_files,
                        changed_loc,
                    },
                )
                .await
                .unwrap();
        }
        let row: (i64, String, i64, i64) = daemon
            .host(|tx| {
                Ok(tx
                    .sql
                    .query_row(
                        "SELECT crossings, mission_id, edited_files, changed_loc FROM lead_direct_work_counters WHERE agent_id = ?1 AND threshold = 'file_edits'",
                        params![LEAD],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .unwrap())
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row,
            (2, MISSION.to_owned(), 5, 90),
            "latest totals overwrite"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn threshold_edges_advise_at_160k_and_record_at_the_190k_cap() {
        let (_dir, daemon) = setup("ship").await;
        assert_eq!(
            daemon.read(|s| hard_cap(s, LEAD)),
            ROTATION_CAP_SMALL_WINDOW_TOKENS
        );
        assert_eq!(observe(&daemon, 159_999).await, ObserveOutcome::default());
        assert_eq!(meta(&daemon).last_context_tokens, 159_999);
        let at_160k = observe(&daemon, 160_000).await;
        assert_eq!((at_160k.advised_gen, at_160k.recorded), (Some(1), None));
        assert_eq!(observe(&daemon, 189_999).await, ObserveOutcome::default());
        let intent = observe(&daemon, 190_000).await.recorded.unwrap();
        assert_eq!(
            (
                intent.rotation_gen,
                intent.target_session_gen,
                intent.observed_tokens
            ),
            (1, 3, 190_000)
        );
        assert_eq!((intent.turn_generation, intent.pin_generation), (1, 3));
        assert_eq!(intent.state, RotationState::Pending);
        assert_eq!(meta(&daemon).rotation, Some(intent));
        let at_cap = observe(&daemon, 220_000).await;
        assert!(
            quiet(&at_cap),
            "a live pending intent is not re-recorded and the advisory stays one-shot"
        );
        assert_eq!(advisories(&daemon), 1);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn non_rotating_roles_only_store_tokens() {
        let (_dir, daemon) = setup("ship").await;
        assert_eq!(
            observe_agent(&daemon, CHILD, 250_000, None).await,
            ObserveOutcome::default(),
            "the role comes from the agent row under the writer"
        );
        let child = daemon.read(|s| s.internal.agents.get(CHILD).cloned().unwrap());
        assert_eq!((child.last_context_tokens, child.rotation), (250_000, None));
        daemon
            .host(|tx| {
                let mut lead = tx.get::<v1::Agent>(LEAD).cloned().unwrap();
                lead.role_key = "sub_coordinator".into();
                tx.put(lead);
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        assert!(observe(&daemon, 250_000).await.recorded.is_some());
        daemon.shutdown();
    }

    #[tokio::test]
    async fn seed_renders_ledger_and_overflow_points_to_scope_manage() {
        let (_dir, daemon) = setup("ship rotation").await;
        let intent = observe(&daemon, 200_000).await.recorded.unwrap();
        let record = seed_record_id(LEAD, intent.rotation_gen);
        assert_eq!(intent.seed_ref.as_deref(), Some(record.as_str()));
        let seed = daemon.read(|s| {
            String::from_utf8(
                s.get::<v1::Chunk>(&format!("{record}/0"))
                    .unwrap()
                    .data
                    .clone(),
            )
            .unwrap()
        });
        assert!(seed.contains("Objective: ship rotation"));
        assert!(seed.contains("- keep the wire additive"));
        assert!(seed.contains("- c-open: rotation applies"));
        assert!(!seed.contains("c-done"));
        assert!(estimate_tokens(&seed) <= seed_budget_tokens());
        daemon.shutdown();

        let (_dir, daemon) = setup(&"x".repeat(3_000)).await;
        let intent = observe(&daemon, 200_000).await.recorded.unwrap();
        let record = intent.seed_ref.unwrap();
        let seed = daemon.read(|s| {
            String::from_utf8(
                s.get::<v1::Chunk>(&format!("{record}/0"))
                    .unwrap()
                    .data
                    .clone(),
            )
            .unwrap()
        });
        assert!(seed.contains("scope_manage(action=\"get\")"));
        assert!(!seed.contains("xxxx"));
        daemon.shutdown();
    }

    #[tokio::test]
    async fn stale_fences_block_apply_and_a_later_sample_supersedes() {
        let (_dir, daemon) = setup("ship").await;
        observe(&daemon, 195_000).await.recorded.unwrap();
        assert_eq!(
            apply(&daemon, 1).await,
            Err(Some(IssueCode::GateBlocked)),
            "turn not settled"
        );
        edit_meta(&daemon, |m| {
            m.turn_generation += 1;
            m.turn_settled = true;
        })
        .await;
        assert_eq!(apply(&daemon, 1).await, Err(Some(IssueCode::StaleTurn)));
        assert_eq!(
            meta(&daemon).rotation.unwrap().state,
            RotationState::Pending
        );
        assert!(
            markers(&daemon)
                .iter()
                .all(|i| !label(i).starts_with("restarted:"))
        );

        let superseded = observe(&daemon, 196_000).await;
        assert_eq!(
            superseded.advised_gen,
            Some(2),
            "the replacement generation is advised, not deduped against the stale one"
        );
        let superseded = superseded.recorded.unwrap();
        assert_eq!(
            (superseded.rotation_gen, superseded.turn_generation),
            (2, 2)
        );
        assert_eq!(
            superseded.target_session_gen, 3,
            "same live session; the never-applied seed record is replaced"
        );
        assert_eq!(
            apply(&daemon, 1).await,
            Err(Some(IssueCode::StaleTurn)),
            "old gen is stale"
        );
        daemon
            .host(|tx| {
                let mut pin = tx.get::<v1::Pin>(LEAD).cloned().unwrap();
                pin.generation += 1;
                tx.put(pin);
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            apply(&daemon, 2).await,
            Err(Some(IssueCode::StaleTurn)),
            "pin moved"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn apply_restarts_compact_writes_pointer_marker_and_is_idempotent() {
        let (_dir, daemon) = setup("ship").await;
        observe(&daemon, 170_000).await;
        observe(&daemon, 191_000).await.recorded.unwrap();
        let before = daemon.read(|s| {
            (
                s.get::<v1::Agent>(LEAD).cloned().unwrap(),
                s.get::<v1::Agent>(CHILD).cloned().unwrap(),
                s.get::<v1::FileLock>(LOCK).cloned().unwrap(),
            )
        });
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();
        let after_first = markers(&daemon);
        assert_eq!(apply(&daemon, 1).await, Ok(false), "replay is a no-op");
        daemon.apply_rotation(LEAD, 1).await.unwrap();
        assert_eq!(
            markers(&daemon),
            after_first,
            "replay writes no second marker"
        );

        let tail: Vec<_> = after_first.iter().rev().take(2).rev().collect();
        assert_eq!(
            tail.iter().map(|i| label(i)).collect::<Vec<_>>(),
            ["restarted:compact", "rotation_seed:1"]
        );
        let new_turn = meta(&daemon).turn_id;
        assert!(
            tail.iter()
                .all(|i| i.turn_id == new_turn && i.wave_id == WAVE)
        );
        let seed = daemon.read(|s| (seed_line(s, tail[0]), seed_line(s, tail[1])));
        assert_eq!(seed.0, None);
        let seed = seed.1.unwrap();
        assert!(seed.starts_with("Rotation seed (gen 1)") && seed.contains("Objective: ship"));
        assert!(estimate_tokens(&seed) <= seed_budget_tokens());

        let m = meta(&daemon);
        assert_eq!(m.rotation.as_ref().unwrap().state, RotationState::Applied);
        assert_eq!(m.turn_generation, 2);
        let after = daemon.read(|s| {
            (
                s.get::<v1::Agent>(LEAD).cloned().unwrap(),
                s.get::<v1::Agent>(CHILD).cloned().unwrap(),
                s.get::<v1::FileLock>(LOCK).cloned().unwrap(),
            )
        });
        assert_eq!(
            (
                crate::state::ref_id(&after.0.r#ref),
                &after.0.parent_id,
                &after.0.wave_id,
                after.0.child_count
            ),
            (
                crate::state::ref_id(&before.0.r#ref),
                &before.0.parent_id,
                &before.0.wave_id,
                before.0.child_count
            )
        );
        assert_eq!(after.1, before.1, "children untouched");
        assert_eq!(after.2, before.2, "file locks untouched");
        daemon.shutdown();
    }

    #[tokio::test]
    async fn stopped_or_recovery_paused_agents_neither_record_nor_apply() {
        let (_dir, daemon) = setup("ship").await;
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| {
            m.turn_settled = true;
            m.recovery_paused = true;
        })
        .await;
        daemon
            .host(|tx| {
                let mut agent = tx.get::<v1::Agent>(LEAD).cloned().unwrap();
                agent.state = Some(v1::AgentState::Stopped as i32);
                tx.put(agent);
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        let before = markers(&daemon);
        assert_eq!(apply(&daemon, 1).await, Err(Some(IssueCode::GateBlocked)));
        let m = meta(&daemon);
        assert!(m.recovery_paused);
        assert_eq!(m.rotation.unwrap().state, RotationState::Pending);
        let state = daemon.read(|s| agent_state(s.get::<v1::Agent>(LEAD).unwrap()));
        assert_eq!(state, Some(v1::AgentState::Stopped));
        assert_eq!(markers(&daemon), before);

        edit_meta(&daemon, |m| m.turn_generation += 1).await;
        assert!(
            quiet(&observe(&daemon, 230_000).await),
            "no advisory or replacement intent for a paused agent"
        );
        assert_eq!(meta(&daemon).rotation.unwrap().rotation_gen, 1);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn oversized_seed_fits_the_real_critical_meter_and_does_not_stall_later_deltas() {
        use crate::mcp::preamble::{
            DeltaPreambleBuilder, PreambleResult, commit_delivered_cursors,
            initialize_cursors_at_head,
        };
        let objective = "a".repeat(1_200);
        let (_dir, daemon) = setup(&objective).await;
        initialize_cursors_at_head(&daemon, LEAD).await.unwrap();
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();

        let seed = daemon.read(|s| {
            let marker = s
                .rows::<v1::TranscriptItem>()
                .values()
                .find(|i| label(i) == "rotation_seed:1")
                .cloned()
                .unwrap();
            seed_line(s, &marker).unwrap()
        });
        assert!(
            estimate_tokens(&format!("{CRITICAL_ENVELOPE_HEAD}{seed}"))
                <= MAX_DELTA_PREAMBLE_TOKENS
        );
        let builder = DeltaPreambleBuilder::new();
        let first = builder.build(&daemon, LEAD, None).await.unwrap();
        let PreambleResult::Delta {
            text,
            deferred_critical_count,
            ..
        } = &first
        else {
            panic!("expected a delta, got {first:?}");
        };
        assert!(text.contains(&seed), "seed rendered whole: {text}");
        assert_eq!(*deferred_critical_count, 0);
        assert!(first.estimated_tokens() <= MAX_DELTA_PREAMBLE_TOKENS);
        commit_delivered_cursors(&daemon, LEAD, first.pending_cursors())
            .await
            .unwrap();

        set_live_session(&daemon, 3).await;
        let next = observe_agent(&daemon, LEAD, 170_000, Some(3)).await;
        assert_eq!(next.advised_gen, Some(2));
        let later = builder.build(&daemon, LEAD, None).await.unwrap();
        assert!(
            later.as_str().contains("rotates to a fresh one"),
            "later delta delivered: {}",
            later.as_str()
        );
        assert!(!later.as_str().contains(&seed), "the seed is not replayed");
        daemon.shutdown();
    }

    #[tokio::test]
    async fn seed_resolves_after_reopening_the_store() {
        let (dir, daemon) = setup("survive restart").await;
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();
        daemon.shutdown();
        drop(daemon);

        let reopened = AkortDaemon::open(
            DaemonConfig::new(&dir.0).with_clock(Arc::new(ManualClock::new(at(11, 0)))),
        )
        .unwrap();
        let seed = reopened.read(|s| {
            let marker = s
                .rows::<v1::TranscriptItem>()
                .values()
                .find(|i| label(i) == "rotation_seed:1")
                .cloned()
                .unwrap();
            seed_line(s, &marker)
        });
        assert!(seed.unwrap().contains("Objective: survive restart"));
        assert_eq!(
            meta(&reopened).rotation.unwrap().state,
            RotationState::Applied
        );
        assert_eq!(
            apply(&reopened, 1).await,
            Ok(false),
            "replay after reopen stays a no-op"
        );
        reopened.shutdown();
    }

    #[tokio::test]
    async fn near_budget_seed_inlines_one_step_over_points_and_matches_the_real_envelope() {
        use crate::mcp::preamble::{
            DeltaPreambleBuilder, PreambleResult, initialize_cursors_at_head,
        };
        let budget = seed_budget_tokens();
        let objective = |n: usize| "a".repeat(n);
        let n = (0..4 * MAX_DELTA_PREAMBLE_TOKENS)
            .rev()
            .find(|n| seed_text(1, Some(&ledger(objective(*n)))).contains("Objective: a"))
            .unwrap();
        let inline = seed_text(1, Some(&ledger(objective(n))));
        assert!(
            estimate_tokens(&inline) >= budget - 1,
            "within a token of the budget"
        );
        assert!(inline.contains("Objective: a"));
        let over = seed_text(1, Some(&ledger(objective(n + 2))));
        assert!(over.contains("scope_manage(action=\"get\")") && !over.contains("Objective:"));

        let (_dir, daemon) = setup(&objective(n)).await;
        initialize_cursors_at_head(&daemon, LEAD).await.unwrap();
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();
        daemon
            .host(|tx| {
                for i in 0..6u64 {
                    let id = format!("handoff-after-seed-{i}");
                    let ordinal = next_ordinal(tx, THREAD);
                    tx.put(v1::TranscriptItem {
                        r#ref: Some(tx.make_ref("transcript", &id, 1)),
                        thread_id: THREAD.into(),
                        ordinal,
                        body: Some(v1::transcript_item::Body::Handoff(v1::HandoffNotice {
                            pin_generation: 100 + i,
                            from_account_key: "account-before-the-handoff".into(),
                            to_account_key: "account-after-the-handoff".into(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    });
                }
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        let built = DeltaPreambleBuilder::new()
            .build(&daemon, LEAD, None)
            .await
            .unwrap();
        let PreambleResult::Delta {
            text,
            deferred_critical_count,
            ..
        } = &built
        else {
            panic!("expected a delta, got {built:?}");
        };
        assert!(
            text.starts_with(CRITICAL_ENVELOPE_HEAD),
            "the duplicated envelope literal matches the preamble: {text}"
        );
        assert!(
            text.contains(&inline),
            "near-budget seed rendered whole: {text}"
        );
        assert!(
            *deferred_critical_count > 0 && text.contains("[OVERFLOW]"),
            "a real overflow pointer is rendered after the seed: {text}"
        );
        assert!(built.estimated_tokens() <= MAX_DELTA_PREAMBLE_TOKENS);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn an_equal_generation_repin_never_arms_from_the_old_account() {
        let (_dir, daemon) = setup("ship").await;
        set_live_session(&daemon, 1).await;
        repin_to_b(&daemon, 1).await;
        let late_a = observe_from(&daemon, 195_000, Some(session_on(ACCOUNT_A, 1))).await;
        assert!(
            quiet(&late_a),
            "A's queued sample at gen 1 is not B's gen 1"
        );
        assert_eq!(meta(&daemon).rotation, None);
        assert_eq!(meta(&daemon).last_context_tokens, 195_000);
        let b = observe_from(&daemon, 195_000, Some(session_on(ACCOUNT_B, 1))).await;
        let intent = b.recorded.unwrap();
        assert_eq!(
            (
                intent.rotation_gen,
                intent.target_session_gen,
                intent.pin_generation
            ),
            (1, 2, 4)
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn a_rotation_on_a_never_has_its_seed_overwritten_by_b() {
        let (_dir, daemon) = setup("seeded on a").await;
        observe(&daemon, 195_000).await.recorded.unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();
        let seed_of = |gen_: u64| {
            daemon.read(|s| {
                let marker = s
                    .rows::<v1::TranscriptItem>()
                    .values()
                    .find(|i| label(i) == format!("rotation_seed:{gen_}"))
                    .cloned()
                    .unwrap();
                seed_line(s, &marker).unwrap()
            })
        };
        let a_seed = seed_of(1);

        repin_to_b(&daemon, 2).await;
        let b = observe_from(&daemon, 195_000, Some(session_on(ACCOUNT_B, 2))).await;
        let intent = b.recorded.unwrap();
        assert_eq!((intent.rotation_gen, intent.target_session_gen), (2, 3));
        assert_ne!(
            intent.seed_ref.as_deref(),
            Some(seed_record_id(LEAD, 1).as_str())
        );
        assert_eq!(
            seed_of(1),
            a_seed,
            "A's applied seed still resolves unchanged"
        );
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 2).await.unwrap();
        assert!(seed_of(2).starts_with("Rotation seed (gen 2)"));
        assert_eq!(seed_of(1), a_seed);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn a_restart_queued_before_the_row_advances_leaves_its_intent_inert() {
        let (_dir, daemon) = setup("ship").await;
        daemon
            .host(|tx| {
                restart_in_tx(tx, LEAD.into(), v1::ContextPolicy::Fresh, None, None).map(|_| ())
            })
            .await
            .unwrap()
            .unwrap();
        let outgoing = observe(&daemon, 195_000).await;
        assert!(
            outgoing.recorded.is_some(),
            "the row has not advanced, so the outgoing session still looks live"
        );
        set_live_session(&daemon, 3).await;
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        let before = markers(&daemon);
        assert_eq!(apply(&daemon, 1).await, Err(Some(IssueCode::StaleTurn)));
        assert_eq!(
            markers(&daemon),
            before,
            "the fresh session is never restarted"
        );
        let fresh = observe_agent(&daemon, LEAD, 196_000, Some(3)).await;
        assert_eq!(
            fresh.recorded.unwrap().rotation_gen,
            2,
            "the fresh session arms its own intent"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn below_the_advisory_threshold_no_session_lookup_is_needed() {
        let (_dir, daemon) = setup("ship").await;
        daemon
            .host(|tx| {
                tx.sql
                    .execute(
                        "DELETE FROM session_handles WHERE agent_id = ?1",
                        params![LEAD],
                    )
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        let below = observe_from(&daemon, 159_999, Some(session_on(ACCOUNT_B, 9))).await;
        assert!(quiet(&below));
        assert_eq!(meta(&daemon).last_context_tokens, 159_999);
        daemon.shutdown();
    }
}
