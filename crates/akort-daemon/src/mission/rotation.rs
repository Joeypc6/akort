//! Lead context rotation: threshold observation, durable fenced intents and their application.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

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
use crate::mcp::advisories::{ADVISORY_MARKER_PREFIX, DirectWorkCounts, LeadDelegationNudge};
use crate::mission::restart_in_tx;
use crate::plan_engine::review_gates::{context_window_for, family_of};
use crate::state::{AgentMeta, DaemonState, RotationIntent, RotationState};
use crate::storage::Tx;
use akort_proto::v1::IssueCode;

/// Receives each usage sample's context size from `AdvisoryTracker::record_usage`.
pub trait ContextSink: Send + Sync {
    fn observe(&self, agent_id: &str, role: CanonicalRole, context_tokens: u64);
}

/// The existing lead direct-work telemetry seam; `RotationSink` writes `lead_direct_work_counters`.
pub use crate::mcp::advisories::DirectWorkTelemetry as DirectWorkSink;

pub const ROTATION_ADVISORY_TOKENS: u64 = 160_000;
pub const ROTATION_CAP_TOKENS: u64 = 220_000;
pub const ROTATION_CAP_SMALL_WINDOW_TOKENS: u64 = 190_000;
pub const PERSIST_COALESCE_TOKENS: u64 = 8_000;
pub const MAX_SEED_TOKENS: usize = 512;
const SEED_BYTES_PER_TOKEN: usize = 4;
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

/// Durable seed record id, keyed by `(agent_id, session_gen)` (§6.3); an `Artifact` plus chunk `<id>/0`.
pub fn seed_record_id(agent_id: &str, session_gen: u64) -> String {
    format!("rotation-seed:{agent_id}:{session_gen}")
}

fn seed_marker_id(agent_id: &str, session_gen: u64) -> String {
    format!("{SEED_LABEL_PREFIX}{agent_id}:{session_gen}")
}

fn rotation_gen_tag(rotation_gen: u64) -> String {
    format!("rotation_gen:{rotation_gen}")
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

/// The generation the next (or currently pending) intent carries; advisories are one-shot per value.
fn upcoming_gen(intent: Option<&RotationIntent>) -> u64 {
    match intent {
        None => 1,
        Some(r) if r.state == RotationState::Pending => r.rotation_gen,
        Some(r) => r.rotation_gen + 1,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Observation {
    role: Option<CanonicalRole>,
    latest: u64,
    last_written: Option<u64>,
}

/// Daemon-backed `ContextSink` and `DirectWorkSink`.
pub struct RotationSink {
    inner: Arc<SinkInner>,
}

struct SinkInner {
    daemon: Arc<AkortDaemon>,
    observed: Mutex<HashMap<String, Observation>>,
}

impl RotationSink {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self {
            inner: Arc::new(SinkInner {
                daemon,
                observed: Mutex::new(HashMap::new()),
            }),
        }
    }
}

impl SinkInner {
    /// In-memory coalescing gate: true when the sample must reach the writer.
    fn plan_write(&self, agent_id: &str, role: CanonicalRole, tokens: u64) -> bool {
        let mut observed = self.observed.lock();
        let obs = observed.entry(agent_id.to_owned()).or_default();
        obs.role = Some(role);
        obs.latest = tokens;
        let due = match obs.last_written {
            None => true,
            Some(last) => {
                last.abs_diff(tokens) >= PERSIST_COALESCE_TOKENS
                    || (rotates(role) && band(last) != band(tokens))
            }
        };
        if due {
            obs.last_written = Some(tokens);
        }
        due
    }

    /// Writes the agent's latest observed sample; a failed write re-arms the next sample.
    async fn persist_latest(&self, agent_id: String) -> Result<ObserveOutcome, Status> {
        let Some(Observation {
            role: Some(role),
            latest,
            ..
        }) = self.observed.lock().get(&agent_id).copied()
        else {
            return Ok(ObserveOutcome::default());
        };
        let agent = agent_id.clone();
        let result = self
            .daemon
            .host(move |tx| observe_in_tx(tx, &agent, role, latest))
            .await
            .and_then(|r| r.map_err(issue_status));
        if result.is_err()
            && let Some(obs) = self.observed.lock().get_mut(&agent_id)
        {
            obs.last_written = None;
        }
        result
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

/// Runs a sink write off the caller's thread; the sinks are called synchronously from the tracker.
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
    fn observe(&self, agent_id: &str, role: CanonicalRole, context_tokens: u64) {
        if !self.inner.plan_write(agent_id, role, context_tokens) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let agent = agent_id.to_owned();
        spawn_write("context_tokens", async move {
            inner.persist_latest(agent).await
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

/// Stores `last_context_tokens` and, for leads and sub-coordinators, evaluates the rotation thresholds.
pub fn observe_in_tx(
    tx: &mut Tx,
    agent_id: &str,
    role: CanonicalRole,
    tokens: u64,
) -> Result<ObserveOutcome, Rejection> {
    let Some(meta) = tx.internal_ref().agents.get(agent_id).cloned() else {
        return Ok(ObserveOutcome::default());
    };
    if meta.last_context_tokens != tokens
        && let Some(meta) = tx.internal().agents.get_mut(agent_id)
    {
        meta.last_context_tokens = tokens;
    }
    let mut outcome = ObserveOutcome::default();
    if !rotates(role) || awaiting_post_rotation_turn(&meta) {
        return Ok(outcome);
    }
    let cap = hard_cap(tx.state(), agent_id);
    if tokens >= ROTATION_ADVISORY_TOKENS {
        let rotation_gen = upcoming_gen(meta.rotation.as_ref());
        if write_rotation_advisory(tx, agent_id, rotation_gen, tokens, cap) {
            outcome.advised_gen = Some(rotation_gen);
        }
    }
    let live_pending = meta
        .rotation
        .as_ref()
        .is_some_and(|r| r.state == RotationState::Pending && fences_hold(tx.state(), agent_id, r));
    if tokens >= cap && !live_pending {
        outcome.recorded = Some(record_rotation_intent(tx, agent_id, tokens)?);
    }
    Ok(outcome)
}

/// Samples carry no generation, so after a rotation only a turn past the restart turn proves a fresh session.
fn awaiting_post_rotation_turn(meta: &AgentMeta) -> bool {
    meta.rotation.as_ref().is_some_and(|r| {
        r.state == RotationState::Applied && meta.turn_generation <= r.turn_generation
    })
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

/// Records a Pending intent fenced on the current turn and pin generations, with its seed stored durably.
pub fn record_rotation_intent(
    tx: &mut Tx,
    agent_id: &str,
    observed_tokens: u64,
) -> Result<RotationIntent, Rejection> {
    let meta = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let previous = meta.rotation.as_ref();
    let rotation_gen = previous.map_or(0, |r| r.rotation_gen) + 1;
    let max_session_gen: u64 = tx
        .sql
        .query_row(
            "SELECT COALESCE(MAX(session_gen), 0) FROM session_handles WHERE agent_id = ?1",
            params![agent_id],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql_failed)?
        .try_into()
        .unwrap_or(0);
    // A prior intent whose session never started must not share (and overwrite) its seed record.
    let target_session_gen =
        (max_session_gen + 1).max(previous.map_or(0, |r| r.target_session_gen + 1));
    let seed = render_seed(tx, &meta.mission_id, agent_id, rotation_gen)?;
    let record_id = seed_record_id(agent_id, target_session_gen);
    tx.put(v1::Artifact {
        r#ref: Some(tx.make_ref("artifacts", &record_id, 1)),
        source_revision: rotation_gen_tag(rotation_gen),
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

/// Seed text (objective, locked decisions, open criteria) within `MAX_SEED_TOKENS`, else a pointer.
fn render_seed(
    tx: &Tx,
    mission_id: &str,
    agent_id: &str,
    rotation_gen: u64,
) -> Result<String, Rejection> {
    let header = format!(
        "Rotation seed (gen {rotation_gen}): this is a fresh session after a context rotation; your agent, children, waves and locks are unchanged."
    );
    let pointer =
        format!("{header}\nReload your scope with scope_manage(action=\"get\") before continuing.");
    let Some(scope) = load_scope(tx, mission_id, agent_id)? else {
        return Ok(pointer);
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
    Ok(if seed.len() > MAX_SEED_TOKENS * SEED_BYTES_PER_TOKEN {
        pointer
    } else {
        seed
    })
}

/// Critical preamble line for a `rotation_seed:<gen>` transcript marker.
pub fn seed_line(state: &DaemonState, item: &v1::TranscriptItem) -> Option<String> {
    let Some(v1::transcript_item::Body::Marker(marker)) = &item.body else {
        return None;
    };
    let rotation_gen: u64 = marker.label.strip_prefix(SEED_LABEL_PREFIX)?.parse().ok()?;
    let (agent_id, session_gen) = marker
        .marker_id
        .strip_prefix(SEED_LABEL_PREFIX)?
        .rsplit_once(':')?;
    let record_id = seed_record_id(agent_id, session_gen.parse().ok()?);
    let record = state.get::<v1::Artifact>(&record_id)?;
    if record.source_revision != rotation_gen_tag(rotation_gen) {
        return None;
    }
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
    if intent.state == RotationState::Applied {
        return Ok(false);
    }
    if !fences_hold(tx.state(), agent_id, &intent) {
        return Err(issue(IssueCode::StaleTurn));
    }
    if !meta.turn_settled {
        return Err(issue(IssueCode::GateBlocked));
    }
    let record_id = intent.seed_ref.clone().ok_or_else(not_found)?;
    let seed_ref = tx.make_ref("artifacts", &record_id, 1);
    restart_in_tx(
        tx,
        agent_id.to_owned(),
        v1::ContextPolicy::Compact,
        Some(seed_ref),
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
            marker_id: seed_marker_id(agent_id, intent.target_session_gen),
            label: format!("{SEED_LABEL_PREFIX}{rotation_gen}"),
        })),
    });
    if let Some(meta) = tx.internal().agents.get_mut(agent_id)
        && let Some(rotation) = meta.rotation.as_mut()
    {
        rotation.state = RotationState::Applied;
        // Once Applied the fence is spent; it now records the restart turn for the stale-sample guard.
        rotation.turn_generation = meta.turn_generation;
    }
    Ok(true)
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
                let scope = v1::LeadScope {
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
                };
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

    async fn observe(daemon: &AkortDaemon, role: CanonicalRole, tokens: u64) -> ObserveOutcome {
        daemon
            .host(move |tx| observe_in_tx(tx, LEAD, role, tokens))
            .await
            .unwrap()
            .unwrap()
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

    #[test]
    fn coalesces_to_one_write_per_8k_except_threshold_bands() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (_dir, daemon) = rt.block_on(setup("ship"));
        let sink = RotationSink::new(daemon.clone());
        let lead = |t| sink.inner.plan_write(LEAD, CanonicalRole::Lead, t);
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
            assert_eq!(lead(tokens), due, "lead sample {tokens}");
        }
        let worker = |t| sink.inner.plan_write(CHILD, CanonicalRole::Implementer, t);
        assert!(worker(159_000));
        assert!(!worker(161_000), "implementers ignore threshold bands");
        assert!(worker(167_000));
        daemon.shutdown();
    }

    #[tokio::test]
    async fn persisted_sample_reaches_agent_meta_through_the_writer() {
        let (_dir, daemon) = setup("ship").await;
        let sink = RotationSink::new(daemon.clone());
        assert!(sink.inner.plan_write(LEAD, CanonicalRole::Lead, 120_000));
        sink.inner.persist_latest(LEAD.into()).await.unwrap();
        assert_eq!(meta(&daemon).last_context_tokens, 120_000);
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
        assert_eq!(
            observe(&daemon, CanonicalRole::Lead, 159_999).await,
            ObserveOutcome::default()
        );
        assert_eq!(meta(&daemon).last_context_tokens, 159_999);
        let at_160k = observe(&daemon, CanonicalRole::Lead, 160_000).await;
        assert_eq!((at_160k.advised_gen, at_160k.recorded), (Some(1), None));
        assert_eq!(
            observe(&daemon, CanonicalRole::Lead, 189_999).await,
            ObserveOutcome::default()
        );
        let intent = observe(&daemon, CanonicalRole::Lead, 190_000)
            .await
            .recorded
            .unwrap();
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
        assert_eq!(
            observe(&daemon, CanonicalRole::Lead, 220_000).await,
            ObserveOutcome::default(),
            "a live pending intent is not re-recorded and the advisory stays one-shot"
        );
        assert_eq!(advisories(&daemon), 1);
        daemon.shutdown();
    }

    #[tokio::test]
    async fn non_rotating_roles_only_store_tokens() {
        let (_dir, daemon) = setup("ship").await;
        for role in [
            CanonicalRole::Implementer,
            CanonicalRole::Root,
            CanonicalRole::Researcher,
        ] {
            assert_eq!(
                observe(&daemon, role, 250_000).await,
                ObserveOutcome::default()
            );
        }
        assert_eq!(meta(&daemon).last_context_tokens, 250_000);
        assert_eq!(meta(&daemon).rotation, None);
        let sub = observe(&daemon, CanonicalRole::SubCoordinator, 250_000).await;
        assert!(sub.recorded.is_some());
        daemon.shutdown();
    }

    #[tokio::test]
    async fn seed_renders_ledger_and_overflow_points_to_scope_manage() {
        let (_dir, daemon) = setup("ship rotation").await;
        let intent = observe(&daemon, CanonicalRole::Lead, 200_000)
            .await
            .recorded
            .unwrap();
        let record = seed_record_id(LEAD, intent.target_session_gen);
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
        assert!(seed.len() <= MAX_SEED_TOKENS * SEED_BYTES_PER_TOKEN);
        daemon.shutdown();

        let (_dir, daemon) = setup(&"x".repeat(3_000)).await;
        let intent = observe(&daemon, CanonicalRole::Lead, 200_000)
            .await
            .recorded
            .unwrap();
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
        observe(&daemon, CanonicalRole::Lead, 195_000)
            .await
            .recorded
            .unwrap();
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

        let superseded = observe(&daemon, CanonicalRole::Lead, 196_000)
            .await
            .recorded
            .unwrap();
        assert_eq!(
            (superseded.rotation_gen, superseded.turn_generation),
            (2, 2)
        );
        assert_eq!(
            superseded.target_session_gen, 4,
            "never reuses the stale intent's seed record"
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
        observe(&daemon, CanonicalRole::Lead, 170_000).await;
        observe(&daemon, CanonicalRole::Lead, 191_000)
            .await
            .recorded
            .unwrap();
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
        assert!(seed.len() / SEED_BYTES_PER_TOKEN <= MAX_SEED_TOKENS);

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
    async fn late_samples_after_apply_wait_for_the_next_turn() {
        let (_dir, daemon) = setup("ship").await;
        observe(&daemon, CanonicalRole::Lead, 170_000).await;
        observe(&daemon, CanonicalRole::Lead, 191_000)
            .await
            .recorded
            .unwrap();
        edit_meta(&daemon, |m| m.turn_settled = true).await;
        daemon.apply_rotation(LEAD, 1).await.unwrap();

        let late = observe(&daemon, CanonicalRole::Lead, 200_000).await;
        assert_eq!(
            late,
            ObserveOutcome::default(),
            "replaced session's late sample"
        );
        assert_eq!(
            meta(&daemon).last_context_tokens,
            200_000,
            "tokens still persist"
        );
        assert_eq!(
            meta(&daemon).rotation.unwrap().state,
            RotationState::Applied
        );
        assert_eq!(advisories(&daemon), 1);

        edit_meta(&daemon, |m| m.turn_generation += 1).await;
        let fresh = observe(&daemon, CanonicalRole::Lead, 195_000).await;
        assert_eq!(
            fresh.advised_gen,
            Some(2),
            "the advisory re-arms for the next rotation_gen"
        );
        let intent = fresh.recorded.unwrap();
        assert_eq!((intent.rotation_gen, intent.turn_generation), (2, 3));
        assert_eq!(advisories(&daemon), 2);
        daemon.shutdown();
    }
}
