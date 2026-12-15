//! Durable `session_handles` rows: fenced CAS state transitions and the admission gate.

use std::sync::Arc;

use akort_proto::v1;
use parking_lot::Mutex;
use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};

use super::pool::{HandoffContext, SessionKey, SessionLaunch};
use crate::daemon::AkortDaemon;
use crate::state::ref_id;
use crate::storage::Tx;

/// `OwnedProcess` ids for harness session processes; other agent processes are background commands.
pub const SESSION_PROCESS_PREFIX: &str = "harness-session:";
const RETRY_ATTEMPT_PREFIX: &str = "retry:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HandleState {
    Warm,
    Hibernating,
    Hibernated,
    Resuming,
    RecoveryHold,
    Closed,
}

impl HandleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warm => "warm",
            Self::Hibernating => "hibernating",
            Self::Hibernated => "hibernated",
            Self::Resuming => "resuming",
            Self::RecoveryHold => "recovery_hold",
            Self::Closed => "closed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [
            Self::Warm,
            Self::Hibernating,
            Self::Hibernated,
            Self::Resuming,
            Self::RecoveryHold,
            Self::Closed,
        ]
        .into_iter()
        .find(|state| state.as_str() == raw)
    }

    /// States in which the agent's work must not reach the session.
    pub fn holds_work(self) -> bool {
        matches!(
            self,
            Self::Hibernating | Self::Resuming | Self::RecoveryHold
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMarker {
    Idle,
    PreSpawn,
    Spawning,
    Running,
}

impl LaunchMarker {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::PreSpawn => "pre_spawn",
            Self::Spawning => "spawning",
            Self::Running => "running",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Idle, Self::PreSpawn, Self::Spawning, Self::Running]
            .into_iter()
            .find(|marker| marker.as_str() == raw)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHandle {
    pub key: SessionKey,
    pub external_session_id: Option<String>,
    pub state: HandleState,
    pub process_gen: i64,
    pub session_gen: i64,
    pub resume_attempt_id: Option<String>,
    pub launch_marker: LaunchMarker,
    pub control_channel_uri: Option<String>,
    pub process_group_token: Option<String>,
    pub session_bind_token: Option<String>,
    pub last_delivered_ordinal: i64,
    pub last_activity_ms: i64,
    pub checkpoint_ref: Option<String>,
}

impl SessionHandle {
    pub fn fence(&self) -> Fence {
        Fence {
            state: self.state,
            process_gen: self.process_gen,
            session_gen: self.session_gen,
        }
    }

    pub fn is_retry_attempt(&self) -> bool {
        self.resume_attempt_id
            .as_deref()
            .is_some_and(|id| id.starts_with(RETRY_ATTEMPT_PREFIX))
    }
}

/// The `(state, process_gen, session_gen)` a transition expects to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    pub state: HandleState,
    pub process_gen: i64,
    pub session_gen: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Busy {
    /// The agent is not in an evictable state (`Done`, `Stopped`, `Failed` or `Waiting`).
    AgentActive,
    /// The session saw activity after it was picked as an eviction candidate.
    ActivityMoved,
    UnsettledEffects(i64),
    Leases(usize),
    PendingApprovals(usize),
    BackgroundCommands(usize),
    /// A claimed outbox dispatch was authorized against this session (or no session); its delivery is in flight.
    DispatchClaimed(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("stale fence for {key:?}: expected {expected:?}")]
    StaleFence { key: SessionKey, expected: Fence },
    #[error("session handle {0:?} not found")]
    NotFound(SessionKey),
    #[error("session handle {0:?} already exists")]
    Exists(SessionKey),
    #[error("agent is not quiescent: {0:?}")]
    Busy(Busy),
    #[error("sqlite: {0}")]
    Sql(String),
    #[error("corrupt session handle: {0}")]
    Corrupt(String),
    #[error("writer unavailable: {0}")]
    Writer(String),
    #[error("agent turn moved from {expected:?} to {found:?}")]
    TurnMoved {
        expected: TurnFence,
        found: TurnFence,
    },
    #[error("effect reconciliation: {0}")]
    Effect(String),
    #[error("launch fenced: {0:?}")]
    Blocked(DispatchBlock),
}

/// The agent's `(turn_generation, pin generation)` captured when an eviction candidate is picked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TurnFence {
    pub turn_gen: u64,
    pub pin_gen: u64,
}

pub fn turn_fence(tx: &Tx, agent_id: &str) -> TurnFence {
    TurnFence {
        turn_gen: tx
            .internal_ref()
            .agents
            .get(agent_id)
            .map(|meta| meta.turn_generation)
            .unwrap_or_default(),
        pin_gen: tx
            .get::<v1::Pin>(agent_id)
            .map(|pin| pin.generation)
            .unwrap_or_default(),
    }
}

fn check_turn_fence(tx: &Tx, agent_id: &str, expected: TurnFence) -> Result<(), StoreError> {
    let found = turn_fence(tx, agent_id);
    if found == expected {
        Ok(())
    } else {
        Err(StoreError::TurnMoved { expected, found })
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error.to_string())
    }
}

/// Runs `decide` under the daemon's SQLite writer; any `Err` rolls the whole transaction back.
pub async fn write<R: Send + 'static>(
    daemon: &AkortDaemon,
    decide: impl FnOnce(&mut Tx) -> Result<R, StoreError> + Send + 'static,
) -> Result<R, StoreError> {
    let failure = Arc::new(Mutex::new(None));
    let slot = failure.clone();
    let outcome = daemon
        .host(move |tx| {
            decide(tx).map_err(|error| {
                *slot.lock() = Some(error);
                crate::error::issue(v1::IssueCode::RevisionConflict)
            })
        })
        .await
        .map_err(|status| StoreError::Writer(status.to_string()))?;
    match outcome {
        Ok(value) => Ok(value),
        Err(rejection) => Err(failure
            .lock()
            .take()
            .unwrap_or_else(|| StoreError::Writer(format!("{rejection:?}")))),
    }
}

const COLUMNS: &str = "agent_id, harness_key, provider_key, account_key, external_session_id, state, process_gen, session_gen, resume_attempt_id, launch_marker_state, control_channel_uri, process_group_token, session_bind_token, last_delivered_ordinal, last_activity_ms, checkpoint_ref";

fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<SessionHandle, StoreError>> {
    let state: String = row.get(5)?;
    let marker: String = row.get(9)?;
    let (Some(state), Some(launch_marker)) =
        (HandleState::parse(&state), LaunchMarker::parse(&marker))
    else {
        return Ok(Err(StoreError::Corrupt(format!("{state}/{marker}"))));
    };
    Ok(Ok(SessionHandle {
        key: SessionKey {
            agent_id: row.get(0)?,
            harness_key: row.get(1)?,
            provider_key: row.get(2)?,
            account_key: row.get(3)?,
        },
        external_session_id: row.get(4)?,
        state,
        process_gen: row.get(6)?,
        session_gen: row.get(7)?,
        resume_attempt_id: row.get(8)?,
        launch_marker,
        control_channel_uri: row.get(10)?,
        process_group_token: row.get(11)?,
        session_bind_token: row.get(12)?,
        last_delivered_ordinal: row.get(13)?,
        last_activity_ms: row.get(14)?,
        checkpoint_ref: row.get(15)?,
    }))
}

fn query(
    sql: &Connection,
    filter: &str,
    args: Vec<Value>,
) -> Result<Vec<SessionHandle>, StoreError> {
    let mut stmt = sql.prepare(&format!(
        "SELECT {COLUMNS} FROM session_handles {filter} ORDER BY agent_id, harness_key, provider_key, account_key"
    ))?;
    let rows = stmt
        .query_map(params_from_iter(args), decode)?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter().collect()
}

fn key_values(key: &SessionKey) -> Vec<Value> {
    vec![
        Value::Text(key.agent_id.clone()),
        Value::Text(key.harness_key.clone()),
        Value::Text(key.provider_key.clone()),
        Value::Text(key.account_key.clone()),
    ]
}

const KEY_FILTER: &str =
    "WHERE agent_id = ?1 AND harness_key = ?2 AND provider_key = ?3 AND account_key = ?4";

pub fn load(sql: &Connection, key: &SessionKey) -> Result<Option<SessionHandle>, StoreError> {
    Ok(query(sql, KEY_FILTER, key_values(key))?.into_iter().next())
}

fn require(sql: &Connection, key: &SessionKey) -> Result<SessionHandle, StoreError> {
    load(sql, key)?.ok_or_else(|| StoreError::NotFound(key.clone()))
}

pub fn list(
    sql: &Connection,
    state: Option<HandleState>,
) -> Result<Vec<SessionHandle>, StoreError> {
    match state {
        Some(state) => query(
            sql,
            "WHERE state = ?1",
            vec![Value::Text(state.as_str().to_owned())],
        ),
        None => query(sql, "", Vec::new()),
    }
}

pub fn list_for_agent(sql: &Connection, agent_id: &str) -> Result<Vec<SessionHandle>, StoreError> {
    query(
        sql,
        "WHERE agent_id = ?1",
        vec![Value::Text(agent_id.to_owned())],
    )
}

pub fn session_process_id(key: &SessionKey) -> String {
    format!(
        "{SESSION_PROCESS_PREFIX}{}:{}:{}:{}",
        key.agent_id, key.harness_key, key.provider_key, key.account_key
    )
}

/// The verified process identity recorded for the session, if it has a child process.
pub fn session_process(tx: &Tx, key: &SessionKey) -> Option<v1::OwnedProcess> {
    tx.get::<v1::OwnedProcess>(&session_process_id(key))
        .cloned()
}

/// Rebuilds the adapter launch for a handle from its row and recorded process identity.
pub fn launch_of(handle: &SessionHandle, process: Option<&v1::OwnedProcess>) -> SessionLaunch {
    SessionLaunch {
        pid: process.map(|p| p.pid),
        start_identity: process.map(|p| p.start_identity.clone()),
        external_session_id: handle.external_session_id.clone().unwrap_or_default(),
        control_channel_uri: handle.control_channel_uri.clone(),
        session_bind_token: handle.session_bind_token.clone().unwrap_or_default(),
        process_group_token: handle.process_group_token.clone(),
    }
}

fn record_process(tx: &mut Tx, key: &SessionKey, launch: &SessionLaunch, session_gen: i64) {
    let id = session_process_id(key);
    match (launch.pid, launch.start_identity.as_deref()) {
        (Some(pid), Some(start_identity)) => {
            let process = v1::OwnedProcess {
                r#ref: Some(tx.make_ref("processes", &id, session_gen.max(0) as u64)),
                environment_id: tx.env.to_owned(),
                agent_id: key.agent_id.clone(),
                pid,
                start_identity: start_identity.to_owned(),
                command_label: key.harness_key.clone(),
                started_at: Some(crate::clock::ts(tx.now)),
            };
            tx.put(process);
        }
        _ => forget_process(tx, key),
    }
}

fn forget_process(tx: &mut Tx, key: &SessionKey) {
    let id = session_process_id(key);
    if tx.get::<v1::OwnedProcess>(&id).is_some() {
        tx.remove::<v1::OwnedProcess>(&id);
    }
}

/// Compare-and-set on `(key, state, process_gen, session_gen[, marker])`; 0 rows changed is a stale fence.
fn cas(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
    marker: Option<LaunchMarker>,
    set: &[(&str, Value)],
) -> Result<SessionHandle, StoreError> {
    let mut args = key_values(key);
    let assignments: Vec<String> = set
        .iter()
        .enumerate()
        .map(|(i, (column, value))| {
            args.push(value.clone());
            format!("{column} = ?{}", i + 5)
        })
        .collect();
    let base = args.len();
    args.push(Value::Text(expected.state.as_str().to_owned()));
    args.push(Value::Integer(expected.process_gen));
    args.push(Value::Integer(expected.session_gen));
    let mut filter = format!(
        "{KEY_FILTER} AND state = ?{} AND process_gen = ?{} AND session_gen = ?{}",
        base + 1,
        base + 2,
        base + 3
    );
    if let Some(marker) = marker {
        args.push(Value::Text(marker.as_str().to_owned()));
        filter.push_str(&format!(" AND launch_marker_state = ?{}", base + 4));
    }
    let changed = tx.sql.execute(
        &format!(
            "UPDATE session_handles SET {} {filter}",
            assignments.join(", ")
        ),
        params_from_iter(args),
    )?;
    if changed == 0 {
        return Err(StoreError::StaleFence {
            key: key.clone(),
            expected,
        });
    }
    require(tx.sql, key)
}

fn text(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |v| Value::Text(v.to_owned()))
}

fn state(value: HandleState) -> Value {
    Value::Text(value.as_str().to_owned())
}

fn marker(value: LaunchMarker) -> Value {
    Value::Text(value.as_str().to_owned())
}

/// Inserts a fresh `warm`/`running` handle for a newly launched session.
pub fn create_warm(
    tx: &mut Tx,
    key: &SessionKey,
    launch: &SessionLaunch,
    now_ms: i64,
) -> Result<SessionHandle, StoreError> {
    if load(tx.sql, key)?.is_some() {
        return Err(StoreError::Exists(key.clone()));
    }
    tx.sql.execute(
        "INSERT INTO session_handles (agent_id, harness_key, provider_key, account_key, external_session_id, state, process_gen, session_gen, launch_marker_state, control_channel_uri, process_group_token, session_bind_token, last_activity_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, 'warm', 1, 1, 'running', ?6, ?7, ?8, ?9)",
        params![
            key.agent_id,
            key.harness_key,
            key.provider_key,
            key.account_key,
            launch.external_session_id,
            launch.control_channel_uri,
            launch.process_group_token,
            launch.session_bind_token,
            now_ms
        ],
    )?;
    record_process(tx, key, launch, 1);
    require(tx.sql, key)
}

/// Records session activity; only a `warm` handle is touched.
pub fn record_activity(tx: &Tx, key: &SessionKey, now_ms: i64) -> Result<bool, StoreError> {
    let mut args = key_values(key);
    args.push(Value::Integer(now_ms));
    let changed = tx.sql.execute(
        &format!(
            "UPDATE session_handles SET last_activity_ms = ?5 {KEY_FILTER} AND state = 'warm'"
        ),
        params_from_iter(args),
    )?;
    Ok(changed == 1)
}

/// Zero unsettled agent effects (incl. MCP claims), leases, pending approvals and background commands.
pub fn quiescence(tx: &Tx, agent_id: &str) -> Result<(), Busy> {
    let unsettled: i64 = tx
        .sql
        .query_row(
            "SELECT COUNT(*) FROM effect_ledger WHERE target_kind = 'agents' AND target_id = ?1 AND state = 'claimed'",
            params![agent_id],
            |row| row.get(0),
        )
        .unwrap_or(i64::MAX);
    if unsettled > 0 {
        return Err(Busy::UnsettledEffects(unsettled));
    }
    let leases = tx
        .rows::<v1::Lease>()
        .values()
        .filter(|lease| lease.holder_id == agent_id)
        .count();
    if leases > 0 {
        return Err(Busy::Leases(leases));
    }
    let approvals = tx
        .rows::<v1::OwnerRequest>()
        .values()
        .filter(|request| request.source_id == agent_id && request.resolution.is_none())
        .count();
    if approvals > 0 {
        return Err(Busy::PendingApprovals(approvals));
    }
    let commands = tx
        .rows::<v1::OwnedProcess>()
        .values()
        .filter(|process| {
            process.agent_id == agent_id
                && !ref_id(&process.r#ref).starts_with(SESSION_PROCESS_PREFIX)
        })
        .count();
    if commands > 0 {
        return Err(Busy::BackgroundCommands(commands));
    }
    Ok(())
}

/// Claimed dispatches holding `key`'s session: a matching or session-less authorization blocks; an unreadable outbox fails closed.
pub fn dispatch_quiescence(tx: &Tx, key: &SessionKey) -> Result<(), Busy> {
    let claimed = crate::mission::claimed_dispatch_keys(tx.sql, &key.agent_id)
        .map(|keys| {
            keys.iter()
                .filter(|claimed| claimed.as_ref().is_none_or(|claimed| claimed == key))
                .count()
        })
        .unwrap_or(usize::MAX);
    match claimed {
        0 => Ok(()),
        count => Err(Busy::DispatchClaimed(count)),
    }
}

/// Outcome recorded for agent effects whose session process died before settling them.
pub const INTERRUPTED_EFFECT_OUTCOME: &str = "interrupted:session_process_exited";

/// Claimed effects attributable to `key`'s session; `None` when another session of the agent may own them.
pub fn attributable_claims(tx: &Tx, key: &SessionKey) -> Result<Option<Vec<String>>, StoreError> {
    let claims: Vec<String> = {
        let mut stmt = tx.sql.prepare(
            "SELECT effect_key FROM effect_ledger WHERE target_kind = 'agents' AND target_id = ?1 AND state = 'claimed' ORDER BY effect_key",
        )?;
        stmt.query_map(params![key.agent_id], |row| row.get(0))?
            .collect::<Result<_, _>>()?
    };
    // Claims carry no session column yet, so only an agent's sole session can own them.
    let sole_session = list_for_agent(tx.sql, &key.agent_id)?
        .iter()
        .all(|handle| handle.key == *key);
    Ok((claims.is_empty() || sole_session).then_some(claims))
}

/// Settles `key`'s attributable claims as interrupted; `None` (nothing settled) when attribution is ambiguous.
pub fn settle_interrupted_effects(
    tx: &mut Tx,
    key: &SessionKey,
    observation_id: &str,
) -> Result<Option<Vec<String>>, StoreError> {
    let Some(keys) = attributable_claims(tx, key)? else {
        return Ok(None);
    };
    for effect_key in &keys {
        crate::plan_engine::settle_effect(
            tx,
            effect_key,
            observation_id,
            INTERRUPTED_EFFECT_OUTCOME,
        )
        .map_err(|rejection| StoreError::Effect(format!("{effect_key}: {rejection:?}")))?;
    }
    Ok(Some(keys))
}

/// Why a stopped or paused agent's session must not be relaunched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeFence {
    Stopped,
    Paused,
}

/// The Stop or Pause fence that forbids relaunching `agent_id`'s session, if any.
pub fn resume_fence(tx: &Tx, agent_id: &str) -> Option<ResumeFence> {
    let stopped = tx
        .get::<v1::Agent>(agent_id)
        .and_then(|agent| agent.state)
        .is_some_and(|state| state == v1::AgentState::Stopped as i32)
        || tx
            .internal_ref()
            .agents
            .get(agent_id)
            .is_some_and(|meta| meta.explicit_stop);
    if stopped {
        return Some(ResumeFence::Stopped);
    }
    let mission_id = crate::mission::mission_of_agent(tx.state(), agent_id)?;
    tx.get::<v1::Mission>(&mission_id)
        .filter(|mission| crate::mission::pause_phase(mission) != v1::PausePhase::Live)
        .map(|_| ResumeFence::Paused)
}

/// Why the dispatcher must not start a turn now; the work stays queued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchBlock {
    RecoveryHold,
    Paused,
    Stopped,
    /// The agent's turn, pin or live session moved since it was checked.
    FenceMoved,
    /// More than one provider's session matches the live pin's `(agent, harness, account)`.
    AmbiguousSession,
    /// Dispatch admission closed for graceful shutdown.
    ShuttingDown,
    ResumeFailed {
        reason: String,
    },
}

impl From<ResumeFence> for DispatchBlock {
    fn from(fence: ResumeFence) -> Self {
        match fence {
            ResumeFence::Stopped => Self::Stopped,
            ResumeFence::Paused => Self::Paused,
        }
    }
}

/// What a claim transaction proved; `key` is `None` when the live pin has no session row (or there is no pin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchAuthorization {
    pub agent_id: String,
    pub key: Option<SessionKey>,
    pub turn_gen: u64,
    pub pin_gen: u64,
    /// The live session's `session_gen`; 0 when `key` is `None`.
    pub session_gen: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchCheck {
    Authorized(DispatchAuthorization),
    /// The live pin's session is hibernated, hibernating or resuming; resume `key`, then re-check.
    Cold(SessionKey),
    Blocked(DispatchBlock),
}

/// The open session of the agent's live pin `(agent, route.harness_key, *, account_key)`; `None` without one.
pub fn live_session(tx: &Tx, agent_id: &str) -> Result<Option<SessionHandle>, DispatchBlock> {
    let Some(pin) = tx.get::<v1::Pin>(agent_id) else {
        return Ok(None);
    };
    let harness_key = pin
        .route
        .as_ref()
        .map(|route| route.harness_key.clone())
        .unwrap_or_default();
    let mut matching = query(
        tx.sql,
        "WHERE agent_id = ?1 AND harness_key = ?2 AND account_key = ?3 AND state != 'closed'",
        vec![
            Value::Text(agent_id.to_owned()),
            Value::Text(harness_key),
            Value::Text(pin.account_key.clone()),
        ],
    )
    .map_err(|error| DispatchBlock::ResumeFailed {
        reason: error.to_string(),
    })?;
    match matching.len() {
        0 | 1 => Ok(matching.pop()),
        _ => Err(DispatchBlock::AmbiguousSession),
    }
}

/// The dispatch gate, evaluated inside the transaction that claims the agent's work.
pub fn check_dispatch(tx: &Tx, agent_id: &str) -> DispatchCheck {
    if let Some(fence) = resume_fence(tx, agent_id) {
        return DispatchCheck::Blocked(fence.into());
    }
    let turn = turn_fence(tx, agent_id);
    let session = match live_session(tx, agent_id) {
        Ok(session) => session,
        Err(block) => return DispatchCheck::Blocked(block),
    };
    let authorized = |key: Option<SessionKey>, session_gen| {
        DispatchCheck::Authorized(DispatchAuthorization {
            agent_id: agent_id.to_owned(),
            key,
            turn_gen: turn.turn_gen,
            pin_gen: turn.pin_gen,
            session_gen,
        })
    };
    match session {
        None => authorized(None, 0),
        Some(handle) => match handle.state {
            HandleState::Warm => authorized(Some(handle.key), handle.session_gen),
            HandleState::Closed => authorized(None, 0),
            HandleState::Hibernated | HandleState::Hibernating | HandleState::Resuming => {
                DispatchCheck::Cold(handle.key)
            }
            HandleState::RecoveryHold => DispatchCheck::Blocked(DispatchBlock::RecoveryHold),
        },
    }
}

/// Re-runs `check_dispatch` at runtime dispatch; anything but the identical authorization blocks.
pub fn revalidate_dispatch(tx: &Tx, auth: &DispatchAuthorization) -> Result<(), DispatchBlock> {
    match check_dispatch(tx, &auth.agent_id) {
        DispatchCheck::Authorized(now) if now == *auth => Ok(()),
        DispatchCheck::Authorized(_) | DispatchCheck::Cold(_) => Err(DispatchBlock::FenceMoved),
        DispatchCheck::Blocked(block) => Err(block),
    }
}

/// Whether `key` may be (re)launched now: no Stop/Pause, the turn unmoved since `turn`, and `key` is the live pin's.
pub fn launch_fence(tx: &Tx, key: &SessionKey, turn: TurnFence) -> Result<(), DispatchBlock> {
    if let Some(fence) = resume_fence(tx, &key.agent_id) {
        return Err(fence.into());
    }
    if turn_fence(tx, &key.agent_id) != turn {
        return Err(DispatchBlock::FenceMoved);
    }
    match live_session(tx, &key.agent_id)? {
        Some(live) if live.key == *key => Ok(()),
        _ => Err(DispatchBlock::FenceMoved),
    }
}

/// `warm → hibernating` after quiescence and the turn cross-fence; advances `process_gen`.
pub fn begin_hibernate(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
    turn: TurnFence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Warm)?;
    check_turn_fence(tx, &key.agent_id, turn)?;
    quiescence(tx, &key.agent_id).map_err(StoreError::Busy)?;
    dispatch_quiescence(tx, key).map_err(StoreError::Busy)?;
    cas(
        tx,
        key,
        expected,
        None,
        &[
            ("state", state(HandleState::Hibernating)),
            ("process_gen", Value::Integer(expected.process_gen + 1)),
            ("checkpoint_ref", Value::Null),
        ],
    )
}

/// Persists the durable checkpoint reference while still `hibernating`, before the process exits.
pub fn record_checkpoint(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
    checkpoint_ref: &str,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Hibernating)?;
    cas(
        tx,
        key,
        expected,
        None,
        &[("checkpoint_ref", text(Some(checkpoint_ref)))],
    )
}

/// `hibernating → hibernated` after exit; requires the recorded `checkpoint_ref` and an unmoved turn.
pub fn commit_hibernated(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
    checkpoint_ref: &str,
    turn: TurnFence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Hibernating)?;
    check_turn_fence(tx, &key.agent_id, turn)?;
    let current = require(tx.sql, key)?;
    if current.checkpoint_ref.as_deref() != Some(checkpoint_ref) {
        return Err(StoreError::StaleFence {
            key: key.clone(),
            expected,
        });
    }
    let handle = cas(
        tx,
        key,
        expected,
        None,
        &[
            ("state", state(HandleState::Hibernated)),
            ("launch_marker_state", marker(LaunchMarker::Idle)),
        ],
    )?;
    forget_process(tx, key);
    Ok(handle)
}

/// `hibernating`/`resuming → recovery_hold`; the process identity is kept until exit is proven.
pub fn hold_for_recovery(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
) -> Result<SessionHandle, StoreError> {
    if !matches!(
        expected.state,
        HandleState::Hibernating | HandleState::Resuming
    ) {
        return Err(StoreError::StaleFence {
            key: key.clone(),
            expected,
        });
    }
    cas(
        tx,
        key,
        expected,
        None,
        &[
            ("state", state(HandleState::RecoveryHold)),
            ("launch_marker_state", marker(LaunchMarker::Idle)),
        ],
    )
}

/// `recovery_hold → hibernated` once the caller proved exit, settled claims and verified `checkpoint_ref`.
pub fn release_recovery(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
    checkpoint_ref: &str,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::RecoveryHold)?;
    let handle = cas(
        tx,
        key,
        expected,
        None,
        &[
            ("state", state(HandleState::Hibernated)),
            ("launch_marker_state", marker(LaunchMarker::Idle)),
            ("checkpoint_ref", text(Some(checkpoint_ref))),
            ("resume_attempt_id", Value::Null),
            ("control_channel_uri", Value::Null),
            ("session_bind_token", Value::Null),
        ],
    )?;
    forget_process(tx, key);
    Ok(handle)
}

pub const HANDOFF_CHECKPOINT_PREFIX: &str = "handoff:";

/// `recovery_hold → hibernated` with no usable checkpoint: records a transcript `handoff_packets` row and drops the native session.
pub fn release_with_handoff(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::RecoveryHold)?;
    let handle = require(tx.sql, key)?;
    let thread_id = tx
        .get::<v1::Agent>(&key.agent_id)
        .map(|agent| agent.thread_id.clone())
        .filter(|thread_id| !thread_id.is_empty())
        .ok_or_else(|| StoreError::Corrupt(format!("agent {} has no thread", key.agent_id)))?;
    let covered_to = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or_default();
    let packet_id = format!(
        "hibernation:{}:{}:{}:{}:{}",
        key.agent_id, key.harness_key, key.provider_key, key.account_key, handle.session_gen
    );
    tx.sql.execute(
        "INSERT OR IGNORE INTO handoff_packets (packet_id, thread_id, from_generation, to_generation, covered_from, covered_to, artifact_ref)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            packet_id,
            thread_id,
            handle.session_gen,
            handle.session_gen + 1,
            handle.last_delivered_ordinal + 1,
            i64::try_from(covered_to).unwrap_or(i64::MAX),
            format!("transcript:{thread_id}"),
        ],
    )?;
    let released = cas(
        tx,
        key,
        expected,
        None,
        &[
            ("state", state(HandleState::Hibernated)),
            ("launch_marker_state", marker(LaunchMarker::Idle)),
            (
                "checkpoint_ref",
                Value::Text(format!("{HANDOFF_CHECKPOINT_PREFIX}{packet_id}")),
            ),
            ("external_session_id", Value::Null),
            ("resume_attempt_id", Value::Null),
            ("control_channel_uri", Value::Null),
            ("session_bind_token", Value::Null),
        ],
    )?;
    forget_process(tx, key);
    Ok(released)
}

/// The transcript handoff a handle released via `release_with_handoff` must be relaunched with.
pub fn handoff_context(
    sql: &Connection,
    handle: &SessionHandle,
) -> Result<Option<HandoffContext>, StoreError> {
    let Some(packet_id) = handle
        .checkpoint_ref
        .as_deref()
        .and_then(|checkpoint_ref| checkpoint_ref.strip_prefix(HANDOFF_CHECKPOINT_PREFIX))
    else {
        return Ok(None);
    };
    sql.query_row(
        "SELECT thread_id, covered_from, covered_to FROM handoff_packets WHERE packet_id = ?1",
        params![packet_id],
        |row| {
            Ok(HandoffContext {
                packet_id: packet_id.to_owned(),
                thread_id: row.get(0)?,
                covered_from: row.get(1)?,
                covered_to: row.get(2)?,
            })
        },
    )
    .map(Some)
    .map_err(|error| StoreError::Corrupt(format!("handoff packet {packet_id}: {error}")))
}

/// Atomic `hibernated → resuming` reservation (`session_gen + 1`, `pre_spawn`), gated by `launch_fence` on the current turn.
pub fn reserve_resume(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
    retry: bool,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Hibernated)?;
    launch_fence(tx, key, turn_fence(tx, &key.agent_id)).map_err(StoreError::Blocked)?;
    reserve(tx, key, expected, Some(LaunchMarker::Idle), retry)
}

/// `hibernating → resuming` when a turn started before the hibernated commit: the turn (`turn`, now live) wins.
pub fn resume_after_turn(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
    turn: TurnFence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Hibernating)?;
    launch_fence(tx, key, turn).map_err(StoreError::Blocked)?;
    reserve(tx, key, expected, None, false)
}

fn reserve(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
    from_marker: Option<LaunchMarker>,
    retry: bool,
) -> Result<SessionHandle, StoreError> {
    let prefix = if retry { RETRY_ATTEMPT_PREFIX } else { "" };
    let attempt = format!("{prefix}{}", uuid::Uuid::now_v7());
    cas(
        tx,
        key,
        expected,
        from_marker,
        &[
            ("state", state(HandleState::Resuming)),
            ("session_gen", Value::Integer(expected.session_gen + 1)),
            ("resume_attempt_id", Value::Text(attempt)),
            ("launch_marker_state", marker(LaunchMarker::PreSpawn)),
            ("control_channel_uri", Value::Null),
            ("session_bind_token", Value::Null),
        ],
    )
}

/// The decision of the transaction that authorizes a launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spawn {
    /// `spawning` committed: the adapter may launch.
    Authorized(SessionHandle),
    /// A fence moved since the reservation; the unstarted reservation went back to `hibernated`.
    Cancelled(SessionHandle, DispatchBlock),
}

/// `pre_spawn → spawning` immediately before the OS spawn or RPC, only while `launch_fence(turn)` still holds.
pub fn mark_spawning(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
    turn: TurnFence,
) -> Result<Spawn, StoreError> {
    check_state(key, expected, HandleState::Resuming)?;
    if let Err(block) = launch_fence(tx, key, turn) {
        return Ok(Spawn::Cancelled(
            cancel_reservation(tx, key, expected)?,
            block,
        ));
    }
    cas(
        tx,
        key,
        expected,
        Some(LaunchMarker::PreSpawn),
        &[("launch_marker_state", marker(LaunchMarker::Spawning))],
    )
    .map(Spawn::Authorized)
}

/// `resuming`/`pre_spawn → hibernated`/`idle`: a reservation that never reached `spawning` launched nothing.
pub fn cancel_reservation(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Resuming)?;
    let reverted = cas(
        tx,
        key,
        expected,
        Some(LaunchMarker::PreSpawn),
        &[
            ("state", state(HandleState::Hibernated)),
            ("launch_marker_state", marker(LaunchMarker::Idle)),
            ("resume_attempt_id", Value::Null),
        ],
    )?;
    forget_process(tx, key);
    Ok(reverted)
}

/// `resuming`/`spawning → recovery_hold`, keeping `spawning` and the attempt id: a launch whose identity is still unknown.
pub fn hold_unconfirmed_launch(
    tx: &Tx,
    key: &SessionKey,
    expected: Fence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Resuming)?;
    cas(
        tx,
        key,
        expected,
        Some(LaunchMarker::Spawning),
        &[("state", state(HandleState::RecoveryHold))],
    )
}

/// Records a late launch's identity on the hold that fenced its attempt; `false` when the row moved on.
pub fn record_held_launch(
    tx: &mut Tx,
    key: &SessionKey,
    session_gen: i64,
    attempt: &str,
    launch: &SessionLaunch,
) -> Result<bool, StoreError> {
    let Some(held) = load(tx.sql, key)? else {
        return Ok(false);
    };
    if held.state != HandleState::RecoveryHold
        || held.session_gen != session_gen
        || held.resume_attempt_id.as_deref() != Some(attempt)
    {
        return Ok(false);
    }
    cas(tx, key, held.fence(), None, &launch_columns(launch))?;
    record_process(tx, key, launch, session_gen);
    Ok(true)
}

/// Persists what the adapter launched while still `resuming`, so a crash can reattach or fence it.
pub fn record_launch(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
    launch: &SessionLaunch,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Resuming)?;
    let handle = cas(
        tx,
        key,
        expected,
        Some(LaunchMarker::Spawning),
        &launch_columns(launch),
    )?;
    record_process(tx, key, launch, expected.session_gen);
    Ok(handle)
}

fn launch_columns(launch: &SessionLaunch) -> Vec<(&'static str, Value)> {
    vec![
        (
            "external_session_id",
            Value::Text(launch.external_session_id.clone()),
        ),
        (
            "control_channel_uri",
            text(launch.control_channel_uri.as_deref()),
        ),
        (
            "process_group_token",
            text(launch.process_group_token.as_deref()),
        ),
        (
            "session_bind_token",
            Value::Text(launch.session_bind_token.clone()),
        ),
    ]
}

/// `resuming → warm` (`running`) with the confirmed launch.
pub fn commit_resumed(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
    launch: &SessionLaunch,
    now_ms: i64,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Resuming)?;
    let mut set = launch_columns(launch);
    set.extend([
        ("state", state(HandleState::Warm)),
        ("launch_marker_state", marker(LaunchMarker::Running)),
        ("last_activity_ms", Value::Integer(now_ms)),
        ("checkpoint_ref", Value::Null),
    ]);
    let handle = cas(tx, key, expected, None, &set)?;
    record_process(tx, key, launch, expected.session_gen);
    Ok(handle)
}

/// `resuming → hibernated` (`idle`) when the launch provably never started; a failed retry holds instead.
pub fn revert_unstarted(
    tx: &mut Tx,
    key: &SessionKey,
    expected: Fence,
) -> Result<SessionHandle, StoreError> {
    check_state(key, expected, HandleState::Resuming)?;
    if require(tx.sql, key)?.is_retry_attempt() {
        return hold_for_recovery(tx, key, expected);
    }
    let handle = cas(
        tx,
        key,
        expected,
        None,
        &[
            ("state", state(HandleState::Hibernated)),
            ("launch_marker_state", marker(LaunchMarker::Idle)),
        ],
    )?;
    forget_process(tx, key);
    Ok(handle)
}

fn check_state(key: &SessionKey, expected: Fence, required: HandleState) -> Result<(), StoreError> {
    if expected.state == required {
        Ok(())
    } else {
        Err(StoreError::StaleFence {
            key: key.clone(),
            expected,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldReason {
    Hibernating,
    Resuming,
    RecoveryHold,
    /// The handle table could not be read; admission fails closed.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Admit,
    Hold { reason: HoldReason },
}

/// Whether new work for `agent_id` may enter its session; evaluate in the tx that admits the work.
pub fn admission(tx: &Tx, agent_id: &str) -> Admission {
    admission_for(tx.sql, agent_id)
}

/// The admission predicate over a connection; fails closed when the handle table cannot be read.
pub fn admission_for(sql: &Connection, agent_id: &str) -> Admission {
    let handles = match list_for_agent(sql, agent_id) {
        Ok(handles) => handles,
        Err(_) => {
            return Admission::Hold {
                reason: HoldReason::Unavailable,
            };
        }
    };
    let reason = handles.iter().find_map(|handle| match handle.state {
        HandleState::Hibernating => Some(HoldReason::Hibernating),
        HandleState::Resuming => Some(HoldReason::Resuming),
        HandleState::RecoveryHold => Some(HoldReason::RecoveryHold),
        _ => None,
    });
    match reason {
        Some(reason) => Admission::Hold { reason },
        None => Admission::Admit,
    }
}

/// Test and seeding helper: writes a handle row verbatim (upsert).
pub fn put_handle(tx: &Tx, handle: &SessionHandle) -> Result<(), StoreError> {
    tx.sql.execute(
        &format!(
            "INSERT OR REPLACE INTO session_handles ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)"
        ),
        params![
            handle.key.agent_id,
            handle.key.harness_key,
            handle.key.provider_key,
            handle.key.account_key,
            handle.external_session_id,
            handle.state.as_str(),
            handle.process_gen,
            handle.session_gen,
            handle.resume_attempt_id,
            handle.launch_marker.as_str(),
            handle.control_channel_uri,
            handle.process_group_token,
            handle.session_bind_token,
            handle.last_delivered_ordinal,
            handle.last_activity_ms,
            handle.checkpoint_ref,
        ],
    )?;
    Ok(())
}

/// Test and seeding helper: makes `key` the agent's live pin, bumping the pin generation.
pub fn put_live_pin(tx: &mut Tx, key: &SessionKey) {
    let generation = tx
        .get::<v1::Pin>(&key.agent_id)
        .map_or(1, |pin| pin.generation + 1);
    let pin = v1::Pin {
        r#ref: Some(tx.make_ref("pins", &key.agent_id, generation)),
        agent_id: key.agent_id.clone(),
        route: Some(v1::RouteTarget {
            harness_key: key.harness_key.clone(),
            ..Default::default()
        }),
        account_key: key.account_key.clone(),
        generation,
        ..Default::default()
    };
    tx.put(pin);
}

/// Test and seeding helper: records the verified process identity a handle's session runs as.
pub fn put_session_process(
    tx: &mut Tx,
    key: &SessionKey,
    launch: &SessionLaunch,
    session_gen: i64,
) {
    record_process(tx, key, launch, session_gen);
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::Arc;

    use akort_proto::v1;

    use super::*;
    use crate::clock::ManualClock;
    use crate::daemon::DaemonConfig;

    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("akort-{label}-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn clock() -> Arc<ManualClock> {
        Arc::new(ManualClock::new(crate::fixture::at(10, 0)))
    }

    pub fn open(dir: &TempDir, clock: Arc<ManualClock>) -> Arc<AkortDaemon> {
        AkortDaemon::open(DaemonConfig::new(&dir.0).with_clock(clock)).expect("open daemon")
    }

    /// Makes `key` its agent's live pin.
    pub async fn pin(daemon: &AkortDaemon, key: &SessionKey) {
        let key = key.clone();
        write(daemon, move |tx| {
            put_live_pin(tx, &key);
            Ok(())
        })
        .await
        .expect("pin");
    }

    pub fn key(agent: &str, harness: &str, account: &str) -> SessionKey {
        SessionKey {
            agent_id: agent.into(),
            harness_key: harness.into(),
            provider_key: "anthropic".into(),
            account_key: account.into(),
        }
    }

    pub fn handle(key: &SessionKey, state: HandleState) -> SessionHandle {
        SessionHandle {
            key: key.clone(),
            external_session_id: Some(format!("ext-{}", key.account_key)),
            state,
            process_gen: 1,
            session_gen: 1,
            resume_attempt_id: None,
            launch_marker: LaunchMarker::Idle,
            control_channel_uri: None,
            process_group_token: None,
            session_bind_token: None,
            last_delivered_ordinal: 0,
            last_activity_ms: 0,
            checkpoint_ref: None,
        }
    }

    pub async fn seed_agent(daemon: &AkortDaemon, agent_id: &str, state: v1::AgentState) {
        let id = agent_id.to_owned();
        write(daemon, move |tx| {
            let agent = v1::Agent {
                r#ref: Some(tx.make_ref("agents", &id, 1)),
                state: Some(state as i32),
                ..Default::default()
            };
            tx.put(agent);
            Ok(())
        })
        .await
        .expect("seed agent");
    }

    pub async fn seed(daemon: &AkortDaemon, handle: SessionHandle) {
        write(daemon, move |tx| put_handle(tx, &handle))
            .await
            .expect("seed handle");
    }

    pub async fn get(daemon: &AkortDaemon, key: &SessionKey) -> SessionHandle {
        let key = key.clone();
        daemon
            .query_ledger(move |sql| Ok(load(sql, &key)))
            .await
            .expect("read")
            .expect("load")
            .expect("handle exists")
    }
}

#[cfg(test)]
mod tests {
    use akort_proto::v1;

    use super::test_support::*;
    use super::*;

    async fn apply<R: Send + 'static>(
        daemon: &AkortDaemon,
        decide: impl FnOnce(&mut Tx) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, StoreError> {
        write(daemon, decide).await
    }

    #[tokio::test]
    async fn transitions_advance_gens_and_reject_stale_fences() {
        let dir = TempDir::new("store-cas");
        let daemon = open(&dir, clock());
        let k = key("a1", "claude", "acct");
        seed(&daemon, handle(&k, HandleState::Warm)).await;
        pin(&daemon, &k).await;
        let warm = get(&daemon, &k).await.fence();

        let kk = k.clone();
        let hibernating = apply(&daemon, move |tx| {
            begin_hibernate(tx, &kk, warm, turn_fence(tx, &kk.agent_id))
        })
        .await
        .unwrap();
        assert_eq!(
            (hibernating.state, hibernating.process_gen),
            (HandleState::Hibernating, 2)
        );
        let kk = k.clone();
        assert!(matches!(
            apply(&daemon, move |tx| begin_hibernate(
                tx,
                &kk,
                warm,
                turn_fence(tx, &kk.agent_id)
            ))
            .await,
            Err(StoreError::StaleFence { .. })
        ));

        let (kk, f) = (k.clone(), hibernating.fence());
        apply(&daemon, move |tx| record_checkpoint(tx, &kk, f, "ckpt-1"))
            .await
            .unwrap();
        let kk = k.clone();
        assert!(matches!(
            apply(&daemon, move |tx| {
                let turn = turn_fence(tx, &kk.agent_id);
                commit_hibernated(tx, &kk, f, "other", turn)
            })
            .await,
            Err(StoreError::StaleFence { .. })
        ));
        let kk = k.clone();
        let hibernated = apply(&daemon, move |tx| {
            let turn = turn_fence(tx, &kk.agent_id);
            commit_hibernated(tx, &kk, f, "ckpt-1", turn)
        })
        .await
        .unwrap();
        assert_eq!(
            (
                hibernated.state,
                hibernated.launch_marker,
                hibernated.checkpoint_ref.as_deref()
            ),
            (HandleState::Hibernated, LaunchMarker::Idle, Some("ckpt-1"))
        );

        let (kk, f) = (k.clone(), hibernated.fence());
        let resuming = apply(&daemon, move |tx| reserve_resume(tx, &kk, f, false))
            .await
            .unwrap();
        assert_eq!(
            (resuming.state, resuming.session_gen, resuming.launch_marker),
            (HandleState::Resuming, 2, LaunchMarker::PreSpawn)
        );
        assert!(resuming.resume_attempt_id.is_some() && !resuming.is_retry_attempt());

        let (kk, f) = (k.clone(), resuming.fence());
        assert!(matches!(
            apply(&daemon, move |tx| {
                let turn = turn_fence(tx, &kk.agent_id);
                mark_spawning(tx, &kk, f, turn)
            })
            .await,
            Ok(Spawn::Authorized(_))
        ));
        let kk = k.clone();
        assert!(matches!(
            apply(&daemon, move |tx| {
                let turn = turn_fence(tx, &kk.agent_id);
                mark_spawning(tx, &kk, f, turn)
            })
            .await,
            Err(StoreError::StaleFence { .. })
        ));
        let launch = SessionLaunch {
            pid: None,
            start_identity: None,
            external_session_id: "ext-new".into(),
            control_channel_uri: None,
            session_bind_token: "bind".into(),
            process_group_token: None,
        };
        let kk = k.clone();
        let warm = apply(&daemon, move |tx| {
            record_launch(tx, &kk, f, &launch)?;
            commit_resumed(tx, &kk, f, &launch, 42)
        })
        .await
        .unwrap();
        assert_eq!(
            (
                warm.state,
                warm.launch_marker,
                warm.last_activity_ms,
                warm.external_session_id.as_deref()
            ),
            (
                HandleState::Warm,
                LaunchMarker::Running,
                42,
                Some("ext-new")
            )
        );
    }

    #[tokio::test]
    async fn concurrent_reservations_admit_exactly_one() {
        let dir = TempDir::new("store-reserve");
        let daemon = open(&dir, clock());
        let k = key("a1", "claude", "acct");
        seed(&daemon, handle(&k, HandleState::Hibernated)).await;
        pin(&daemon, &k).await;
        let fence = get(&daemon, &k).await.fence();
        let (k1, k2) = (k.clone(), k.clone());
        let (first, second) = tokio::join!(
            apply(&daemon, move |tx| reserve_resume(tx, &k1, fence, false)),
            apply(&daemon, move |tx| reserve_resume(tx, &k2, fence, false)),
        );
        let wins = [&first, &second].iter().filter(|r| r.is_ok()).count();
        assert_eq!(wins, 1, "{first:?} {second:?}");
        assert_eq!(get(&daemon, &k).await.session_gen, 2);
    }

    #[tokio::test]
    async fn revert_unstarted_retries_once_then_holds() {
        let dir = TempDir::new("store-revert");
        let daemon = open(&dir, clock());
        let k = key("a1", "claude", "acct");
        seed(&daemon, handle(&k, HandleState::Hibernated)).await;
        pin(&daemon, &k).await;
        for (retry, expected) in [
            (false, HandleState::Hibernated),
            (true, HandleState::RecoveryHold),
        ] {
            let kk = k.clone();
            let reverted = apply(&daemon, move |tx| {
                let h = load(tx.sql, &kk)?.unwrap();
                let reserved = reserve_resume(tx, &kk, h.fence(), retry)?;
                revert_unstarted(tx, &kk, reserved.fence())
            })
            .await
            .unwrap();
            assert_eq!(
                (reverted.state, reverted.launch_marker),
                (expected, LaunchMarker::Idle)
            );
        }
    }

    #[tokio::test]
    async fn admission_holds_while_hibernating_and_in_recovery() {
        let dir = TempDir::new("store-admission");
        let daemon = open(&dir, clock());
        let (k, other) = (key("a1", "claude", "acct"), key("a2", "claude", "acct"));
        seed(&daemon, handle(&k, HandleState::Warm)).await;
        seed(&daemon, handle(&other, HandleState::Hibernating)).await;

        let kk = k.clone();
        let (before, during) = apply(&daemon, move |tx| {
            let before = admission(tx, "a1");
            let h = load(tx.sql, &kk)?.unwrap();
            begin_hibernate(tx, &kk, h.fence(), turn_fence(tx, &kk.agent_id))?;
            Ok((before, admission(tx, "a1")))
        })
        .await
        .unwrap();
        assert_eq!(before, Admission::Admit);
        assert_eq!(
            during,
            Admission::Hold {
                reason: HoldReason::Hibernating
            }
        );

        let kk = k.clone();
        let settled = apply(&daemon, move |tx| {
            let h = load(tx.sql, &kk)?.unwrap();
            record_checkpoint(tx, &kk, h.fence(), "c")?;
            let turn = turn_fence(tx, &kk.agent_id);
            commit_hibernated(tx, &kk, h.fence(), "c", turn)?;
            Ok(admission(tx, "a1"))
        })
        .await
        .unwrap();
        assert_eq!(settled, Admission::Admit);

        let kk = other.clone();
        let held = apply(&daemon, move |tx| {
            let h = load(tx.sql, &kk)?.unwrap();
            hold_for_recovery(tx, &kk, h.fence())?;
            Ok(admission(tx, "a2"))
        })
        .await
        .unwrap();
        assert_eq!(
            held,
            Admission::Hold {
                reason: HoldReason::RecoveryHold
            }
        );
    }

    #[tokio::test]
    async fn quiescence_blocks_on_effects_leases_approvals_and_commands() {
        let dir = TempDir::new("store-quiescence");
        let daemon = open(&dir, clock());
        let busy = |daemon: &Arc<AkortDaemon>| {
            let daemon = daemon.clone();
            async move { apply(&daemon, |tx| Ok(quiescence(tx, "a1"))).await.unwrap() }
        };
        assert_eq!(busy(&daemon).await, Ok(()));

        apply(&daemon, |tx| {
            tx.sql.execute(
                "INSERT INTO effect_ledger (effect_key, mission_id, target_kind, target_id, claim_generation, state, claimed_cursor) VALUES ('e1', 'm', 'agents', 'a1', 1, 'claimed', 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(busy(&daemon).await, Err(Busy::UnsettledEffects(1)));
        apply(&daemon, |tx| {
            tx.sql
                .execute("UPDATE effect_ledger SET state = 'settled'", [])?;
            let lease = v1::Lease {
                r#ref: Some(tx.make_ref("leases", "l1", 1)),
                holder_id: "a1".into(),
                ..Default::default()
            };
            tx.put(lease);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(busy(&daemon).await, Err(Busy::Leases(1)));
        apply(&daemon, |tx| {
            tx.remove::<v1::Lease>("l1");
            let request = v1::OwnerRequest {
                r#ref: Some(tx.make_ref("requests", "r1", 1)),
                source_id: "a1".into(),
                ..Default::default()
            };
            tx.put(request);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(busy(&daemon).await, Err(Busy::PendingApprovals(1)));
        apply(&daemon, |tx| {
            tx.remove::<v1::OwnerRequest>("r1");
            let process = v1::OwnedProcess {
                r#ref: Some(tx.make_ref("processes", "cargo-1", 1)),
                agent_id: "a1".into(),
                pid: 1,
                start_identity: "x".into(),
                ..Default::default()
            };
            tx.put(process);
            let session = SessionLaunch {
                pid: Some(2),
                start_identity: Some("y".into()),
                external_session_id: "s".into(),
                control_channel_uri: None,
                session_bind_token: "b".into(),
                process_group_token: None,
            };
            put_session_process(tx, &key("a1", "claude", "acct"), &session, 1);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(busy(&daemon).await, Err(Busy::BackgroundCommands(1)));
    }

    #[tokio::test]
    async fn failed_decision_rolls_back_every_write() {
        let dir = TempDir::new("store-rollback");
        let daemon = open(&dir, clock());
        let k = key("a1", "claude", "acct");
        seed(&daemon, handle(&k, HandleState::Warm)).await;
        pin(&daemon, &k).await;
        let kk = k.clone();
        let failed = apply(&daemon, move |tx| -> Result<(), StoreError> {
            let h = load(tx.sql, &kk)?.unwrap();
            begin_hibernate(tx, &kk, h.fence(), turn_fence(tx, &kk.agent_id))?;
            Err(StoreError::NotFound(kk))
        })
        .await;
        assert!(matches!(failed, Err(StoreError::NotFound(_))));
        assert_eq!(
            get(&daemon, &k).await.fence(),
            handle(&k, HandleState::Warm).fence()
        );
    }

    #[tokio::test]
    async fn admission_for_reads_any_connection_and_fails_closed() {
        let dir = TempDir::new("store-admission-for");
        let daemon = open(&dir, clock());
        seed(
            &daemon,
            handle(&key("a1", "claude", "x"), HandleState::Warm),
        )
        .await;
        seed(
            &daemon,
            handle(&key("a1", "claude", "y"), HandleState::Resuming),
        )
        .await;
        seed(
            &daemon,
            handle(&key("a2", "claude", "x"), HandleState::Hibernated),
        )
        .await;
        let (a1, a2) = daemon
            .query_ledger(|sql| Ok((admission_for(sql, "a1"), admission_for(sql, "a2"))))
            .await
            .unwrap();
        assert_eq!(
            a1,
            Admission::Hold {
                reason: HoldReason::Resuming
            }
        );
        assert_eq!(a2, Admission::Admit);
        let empty = Connection::open_in_memory().unwrap();
        assert_eq!(
            admission_for(&empty, "a1"),
            Admission::Hold {
                reason: HoldReason::Unavailable
            }
        );
    }

    #[tokio::test]
    async fn account_scoped_handles_stay_separate() {
        let dir = TempDir::new("store-accounts");
        let daemon = open(&dir, clock());
        let (a, b) = (key("a1", "claude", "acct-a"), key("a1", "claude", "acct-b"));
        let launch = |id: &str| SessionLaunch {
            pid: Some(7),
            start_identity: Some(format!("{id}@boot")),
            external_session_id: id.into(),
            control_channel_uri: None,
            session_bind_token: "b".into(),
            process_group_token: None,
        };
        let (la, lb) = (launch("sa"), launch("sb"));
        let (ka, kb) = (a.clone(), b.clone());
        apply(&daemon, move |tx| {
            create_warm(tx, &ka, &la, 1)?;
            create_warm(tx, &kb, &lb, 2)?;
            assert!(matches!(
                create_warm(tx, &ka, &la, 3),
                Err(StoreError::Exists(_))
            ));
            assert_eq!(session_process(tx, &ka).unwrap().start_identity, "sa@boot");
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            get(&daemon, &a).await.external_session_id.as_deref(),
            Some("sa")
        );
        assert_eq!(
            get(&daemon, &b).await.external_session_id.as_deref(),
            Some("sb")
        );
        let all = daemon
            .query_ledger(|sql| Ok(list_for_agent(sql, "a1")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(all.len(), 2);
    }
}
