//! Routing and recovery decisions: sticky account pins, AIMD admission for burst 429s, Tier 1 pool
//! rollover, Tier 2 ordered fallback chains, failback modes, account lifecycle and recovery batches.

use akort_proto::v1;
use akort_proto::v1::{
    AccountDrainPolicy, AccountHealth, AccountLifecycleStatus as Status, AgentState, CacheImpact,
    ContextPolicy, ErrorClass, FailbackPolicy, HandoffReason, IssueCode, RecoveryOutcomeStatus,
    RouteApplyTiming, RouteEventKind, RouteExecutionMode,
};
use prost::Message;
use rusqlite::{OptionalExtension, params};

use crate::clock::{digest_hex, from_ts, ts};
use crate::error::{invalid, issue, not_found, revision_conflict};
use crate::mission::{
    bump, enum_field, expect_revision, mission_of_agent, pause_phase, refresh_mission, required,
    revision, set_agent_state, target,
};
use crate::state::{
    AccountMeta, AgentMeta, DaemonState, PendingRouteSwitch, account_health, account_status,
    agent_state, ref_id,
};
use crate::storage::{Accepted, Decision, Tx};

pub const DEFAULT_ACCOUNT_CAPACITY: u32 = 8;
pub const MAX_RESUME_SELECTION: usize = 100;

/// The single reaction each classified provider error maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reaction {
    /// Same pin and session under `ReconnectingOverlay`; probes spend zero model tokens.
    Reconnecting,
    /// Burst 429: active pin retained, new launches on the account AIMD-throttled.
    ThrottleNewLaunches,
    /// Confirmed quota exhaustion: cool the account and roll over (Tier 1, then Tier 2).
    CooldownAndRollover,
    /// Reopen from the WAL checkpoint on the original pin without replaying committed tools.
    Reattach,
    /// Invalid credentials, model or route: the only class allowed to say "not accepted".
    NotAccepted,
}

pub fn react(class: ErrorClass) -> Reaction {
    match class {
        ErrorClass::TransientNetwork | ErrorClass::ProviderOutage => Reaction::Reconnecting,
        ErrorClass::MicroRateLimit => Reaction::ThrottleNewLaunches,
        ErrorClass::MacroQuotaExhausted => Reaction::CooldownAndRollover,
        ErrorClass::SessionLost => Reaction::Reattach,
        ErrorClass::FatalConfig => Reaction::NotAccepted,
    }
}

/// What a provider error report did; duplicate reports of an already-advanced pin are `Stale`.
#[derive(Debug, Clone, PartialEq)]
pub enum ErrorOutcome {
    Stale,
    Applied {
        reaction: Reaction,
        pin: Option<Box<v1::Pin>>,
    },
}

pub fn aimd_halve(meta: &mut AccountMeta) {
    meta.aimd_window = (meta.aimd_window / 2).max(1);
    meta.launches_in_window = 0;
}

pub fn aimd_grow(meta: &mut AccountMeta) {
    meta.aimd_window = (meta.aimd_window + 1).min(meta.aimd_capacity.max(1));
    meta.launches_in_window = 0;
}

pub fn aimd_admits(meta: &AccountMeta, now_ms: i64) -> bool {
    let retry_clear = meta
        .retry_after_until_ms
        .is_none_or(|until| now_ms >= until);
    retry_clear && meta.launches_in_window < meta.aimd_window.max(1)
}

fn now_ms(tx: &Tx) -> i64 {
    tx.now.timestamp_millis()
}

fn account_health_admits(account: &v1::Account) -> bool {
    matches!(
        account_health(account),
        Some(AccountHealth::Healthy | AccountHealth::Unknown)
    )
}

fn account_health_rank(account: &v1::Account) -> u8 {
    match account_health(account) {
        Some(AccountHealth::Healthy) => 0,
        Some(AccountHealth::Unknown) => 1,
        _ => 2,
    }
}

/// Only ACTIVE accounts with healthy or unverified health admit new pins, subject to AIMD and slot capacity.
pub fn account_admits(state: &DaemonState, account_key: &str, now_ms: i64) -> bool {
    let Some(account) = state.get::<v1::Account>(account_key) else {
        return false;
    };
    if account_status(account) != Some(Status::AccountStatusActive)
        || !account_health_admits(account)
    {
        return false;
    }
    if let (Some(used), Some(total)) = (account.slots_used, account.slots_total)
        && used >= total
    {
        return false;
    }
    state
        .internal
        .accounts
        .get(account_key)
        .is_none_or(|meta| aimd_admits(meta, now_ms))
}

fn used_fraction(state: &DaemonState, account_key: &str) -> f64 {
    state
        .tables
        .quotas
        .values()
        .filter(|quota| quota.account_key == account_key)
        .map(|quota| quota.used_fraction)
        .fold(0.0, f64::max)
}

fn pin_count(state: &DaemonState, account_key: &str) -> usize {
    state
        .tables
        .pins
        .values()
        .filter(|pin| pin.account_key == account_key)
        .count()
}

/// Eligible accounts of a pool ranked by verified health, unreserved headroom, workload, then stable key.
pub fn ranked_accounts(state: &DaemonState, pool_key: &str, now_ms: i64) -> Vec<String> {
    let mut eligible: Vec<(String, u8, f64, usize)> = state
        .internal
        .accounts
        .iter()
        .filter(|(key, meta)| meta.pool_key == pool_key && account_admits(state, key, now_ms))
        .map(|(key, _)| {
            let health_rank = state.get::<v1::Account>(key).map_or(2, account_health_rank);
            (
                key.clone(),
                health_rank,
                used_fraction(state, key),
                pin_count(state, key),
            )
        })
        .collect();
    eligible.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.3.cmp(&b.3))
            .then(a.0.cmp(&b.0))
    });
    eligible.into_iter().map(|(key, _, _, _)| key).collect()
}

/// `LOCAL_EXECUTION` keeps inference on the execution host; remote inference must name another host.
pub fn validate_route(
    route: &v1::RouteTarget,
    execution_env: &str,
) -> Result<RouteExecutionMode, crate::error::Rejection> {
    let mode: RouteExecutionMode = enum_field("route.execution_mode", route.execution_mode)?;
    if route.harness_key.is_empty() || route.pool_key.is_empty() {
        return Err(invalid());
    }
    let same_host = route.environment_id.is_empty() || route.environment_id == execution_env;
    match (mode, same_host) {
        (RouteExecutionMode::LocalExecution, true) => Ok(mode),
        (RouteExecutionMode::RemoteInferenceLocalExecution, false) => Ok(mode),
        _ => Err(invalid()),
    }
}

pub fn resolve_policy(
    state: &DaemonState,
    mission_id: &str,
    role_key: &str,
    pool_key: &str,
) -> Option<v1::FallbackPolicy> {
    use v1::fallback_policy::Scope;
    let find = |wanted: &dyn Fn(&Scope) -> bool| {
        state
            .tables
            .policies
            .values()
            .find(|policy| policy.scope.as_ref().is_some_and(wanted))
            .cloned()
    };
    find(&|scope| matches!(scope, Scope::MissionId(id) if id == mission_id))
        .or_else(|| find(&|scope| matches!(scope, Scope::RoleKey(key) if key == role_key)))
        .or_else(|| {
            (!pool_key.is_empty())
                .then(|| find(&|scope| matches!(scope, Scope::PoolKey(key) if key == pool_key)))
                .flatten()
        })
}

pub struct RouteCandidate {
    pub ordinal: u64,
    pub route: v1::RouteTarget,
    pub trigger: v1::FallbackTrigger,
}

/// Primary (ordinal 0) followed by the policy's chain entries in ordinal order.
pub fn policy_routes(state: &DaemonState, policy: &v1::FallbackPolicy) -> Vec<RouteCandidate> {
    let trigger = policy.trigger.unwrap_or_default();
    let mut routes = vec![RouteCandidate {
        ordinal: 0,
        route: policy.primary.clone().unwrap_or_default(),
        trigger,
    }];
    let chain_id = policy
        .chain
        .as_ref()
        .map(|chain| ref_id(&chain.r#ref))
        .unwrap_or_default();
    let prefix = format!("{chain_id}/");
    let mut entries: Vec<&v1::FallbackEntry> = state
        .tables
        .fallback_entries
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
        .map(|(_, entry)| entry)
        .collect();
    entries.sort_by_key(|entry| entry.ordinal);
    routes.extend(entries.into_iter().map(|entry| RouteCandidate {
        ordinal: entry.ordinal,
        route: entry.route.clone().unwrap_or_default(),
        trigger: entry.trigger_override.unwrap_or(trigger),
    }));
    routes
}

fn policy_id(policy: &v1::FallbackPolicy) -> String {
    ref_id(&policy.r#ref)
}

fn failback_mode(policy: &v1::FallbackPolicy) -> FailbackPolicy {
    policy
        .failback
        .and_then(|raw| FailbackPolicy::try_from(raw).ok())
        .unwrap_or(FailbackPolicy::FailbackNewAgentsImmediately)
}

#[allow(clippy::too_many_arguments)]
fn new_route_event(
    tx: &mut Tx,
    agent_id: &str,
    generation: u64,
    kind: RouteEventKind,
    from: Option<&v1::Pin>,
    to: Option<(&v1::RouteTarget, &str)>,
    cause: Option<ErrorClass>,
    reason: &str,
) {
    let id = tx.next_id("route-event");
    let event = v1::RouteEvent {
        r#ref: Some(tx.make_ref("route_events", &id, 1)),
        agent_id: agent_id.to_owned(),
        pin_generation: generation,
        kind: Some(kind as i32),
        from_route: from.and_then(|pin| pin.route.clone()),
        to_route: to.map(|(route, _)| route.clone()),
        from_account_key: from.map(|pin| pin.account_key.clone()).unwrap_or_default(),
        to_account_key: to
            .map(|(_, account)| account.to_owned())
            .unwrap_or_default(),
        cause: cause.map(|class| class as i32),
        reason_code: reason.to_owned(),
        occurred_at: Some(ts(tx.now)),
    };
    tx.put(event);
}

pub(crate) fn emit_handoff_transcript(
    tx: &mut Tx,
    agent_id: &str,
    from_pin: Option<&v1::Pin>,
    to_pin: &v1::Pin,
    reason: HandoffReason,
    context_policy: ContextPolicy,
) {
    let Some(agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return;
    };
    let from_route = from_pin.and_then(|pin| pin.route.as_ref());
    let to_route = to_pin.route.as_ref();
    let same_harness_and_model = match (from_route, to_route) {
        (Some(a), Some(b)) => a.harness_key == b.harness_key && a.model_key == b.model_key,
        _ => false,
    };
    let same_account = from_pin.is_some_and(|pin| pin.account_key == to_pin.account_key);
    let cache_impact = match context_policy {
        ContextPolicy::Fresh => CacheImpact::Cold,
        _ if !same_harness_and_model => CacheImpact::Cold,
        ContextPolicy::Keep if same_account => CacheImpact::Warm,
        _ => CacheImpact::Partial,
    };
    let max_ordinal = tx
        .rows::<v1::TranscriptItem>()
        .values()
        .filter(|item| item.thread_id == agent.thread_id)
        .map(|item| item.ordinal)
        .max()
        .unwrap_or(0);
    let turn_id = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .map(|meta| meta.turn_id.clone())
        .unwrap_or_default();
    let id = tx.next_id("transcript");
    let item = v1::TranscriptItem {
        r#ref: Some(tx.make_ref("transcript", &id, 1)),
        thread_id: agent.thread_id,
        turn_id,
        wave_id: agent.wave_id.unwrap_or_default(),
        ordinal: max_ordinal + 1,
        occurred_at: Some(ts(tx.now)),
        body: Some(v1::transcript_item::Body::Handoff(v1::HandoffNotice {
            from_route: from_pin.and_then(|pin| pin.route.clone()),
            to_route: to_pin.route.clone(),
            reason: Some(reason as i32),
            summary_stats: None,
            cache_impact: Some(cache_impact as i32),
            from_account_key: from_pin
                .map(|pin| pin.account_key.clone())
                .unwrap_or_default(),
            to_account_key: to_pin.account_key.clone(),
            context_policy: Some(context_policy as i32),
            pin_generation: to_pin.generation,
            artifact_ref: None,
        })),
    };
    tx.put(item);
}

/// Installs the agent's single active pin at `generation`, debiting one launch from the account window.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_pin(
    tx: &mut Tx,
    agent_id: &str,
    route: v1::RouteTarget,
    account_key: &str,
    generation: u64,
    kind: RouteEventKind,
    cause: Option<ErrorClass>,
    reason: &str,
) -> v1::Pin {
    let previous = tx.get::<v1::Pin>(agent_id).cloned();
    let pin = v1::Pin {
        r#ref: Some(tx.make_ref("pins", agent_id, generation)),
        agent_id: agent_id.to_owned(),
        route: Some(route.clone()),
        account_key: account_key.to_owned(),
        generation,
        checkpoint_ref: previous.as_ref().and_then(|p| p.checkpoint_ref.clone()),
        inference_slot_lease_id: None,
    };
    tx.put(pin.clone());
    if let Some(meta) = tx.internal().accounts.get_mut(account_key) {
        meta.launches_in_window += 1;
    }
    new_route_event(
        tx,
        agent_id,
        generation,
        kind,
        previous.as_ref(),
        Some((&route, account_key)),
        cause,
        reason,
    );
    if let Some(mut agent) = tx.get::<v1::Agent>(agent_id).cloned() {
        agent.pin_ref = pin.r#ref.clone();
        bump(&mut agent.r#ref);
        tx.put(agent);
    }
    let same_model = previous
        .as_ref()
        .and_then(|p| p.route.as_ref())
        .is_some_and(|r| r.harness_key == route.harness_key && r.model_key == route.model_key);
    let auto_policy = if same_model {
        ContextPolicy::Keep
    } else {
        ContextPolicy::Compact
    };
    match kind {
        RouteEventKind::Rollover => {
            let handoff_reason = match cause {
                Some(ErrorClass::MacroQuotaExhausted) | None => HandoffReason::Quota,
                Some(_) => HandoffReason::Outage,
            };
            emit_handoff_transcript(
                tx,
                agent_id,
                previous.as_ref(),
                &pin,
                handoff_reason,
                auto_policy,
            );
        }
        RouteEventKind::Failback => {
            emit_handoff_transcript(
                tx,
                agent_id,
                previous.as_ref(),
                &pin,
                HandoffReason::Failback,
                auto_policy,
            );
        }
        _ => {}
    }
    pin
}

fn resolve_route_account(
    tx: &Tx,
    target_route: &v1::RouteTarget,
    target_account_key: Option<&str>,
) -> Result<String, crate::error::Rejection> {
    if tx
        .get::<v1::Pool>(&target_route.pool_key)
        .is_some_and(|pool| pool.harness_key != target_route.harness_key)
    {
        return Err(invalid());
    }
    match target_account_key.filter(|key| !key.is_empty()) {
        Some(key) => {
            let account = tx.get::<v1::Account>(key).ok_or_else(not_found)?;
            let in_pool = tx
                .internal_ref()
                .accounts
                .get(key)
                .is_some_and(|meta| meta.pool_key == target_route.pool_key);
            if !in_pool || account.harness_key != target_route.harness_key {
                return Err(invalid());
            }
            if !account_admits(tx.state(), key, now_ms(tx)) {
                return Err(issue(IssueCode::GateBlocked));
            }
            Ok(key.to_owned())
        }
        None => ranked_accounts(tx.state(), &target_route.pool_key, now_ms(tx))
            .into_iter()
            .find(|key| {
                tx.get::<v1::Account>(key)
                    .is_some_and(|a| a.harness_key == target_route.harness_key)
            })
            .ok_or_else(|| issue(IssueCode::GateBlocked)),
    }
}

fn pending_route_target(tx: &Tx, agent_id: &str, pending: &PendingRouteSwitch) -> v1::Target {
    if !pending.target_bytes.is_empty()
        && let Ok(decoded) = v1::Target::decode(pending.target_bytes.as_slice())
    {
        return decoded;
    }
    v1::Target {
        environment_id: tx.env.to_owned(),
        entity_id: Some(agent_id.to_owned()),
        ..Default::default()
    }
}

fn resolve_pending_route_device(
    tx: &Tx,
    pending: &PendingRouteSwitch,
) -> Result<Option<String>, crate::error::Rejection> {
    if pending.command_id.is_empty() || pending.actor.is_empty() {
        return Ok(None);
    }
    if !pending.device_id.is_empty() {
        return Ok(Some(pending.device_id.clone()));
    }
    tx.resolve_legacy_receipt_device(&pending.actor, &pending.command_id)
        .map_err(|_| issue(IssueCode::Unsupported))
}

fn settle_pending_route_completed(
    tx: &mut Tx,
    agent_id: &str,
    pending: PendingRouteSwitch,
    next: &v1::Pin,
) -> Result<(), crate::error::Rejection> {
    let Some(device_id) = resolve_pending_route_device(tx, &pending)? else {
        return Ok(());
    };
    let target = pending_route_target(tx, agent_id, &pending);
    tx.settle_receipt(
        pending.actor,
        device_id,
        v1::Receipt {
            client_request_id: pending.command_id,
            target: Some(target),
            phase: Some(v1::ReceiptPhase::Completed as i32),
            revision: next.generation,
            result: next.r#ref.clone(),
            ..Default::default()
        },
    );
    Ok(())
}

fn settle_pending_route_rejected(
    tx: &mut Tx,
    agent_id: &str,
    pending: PendingRouteSwitch,
    code: IssueCode,
    current_revision: u64,
    winner: Option<v1::Ref>,
) -> Result<(), crate::error::Rejection> {
    let Some(device_id) = resolve_pending_route_device(tx, &pending)? else {
        return Ok(());
    };
    let target = pending_route_target(tx, agent_id, &pending);
    tx.settle_receipt(
        pending.actor,
        device_id,
        v1::Receipt {
            client_request_id: pending.command_id,
            target: Some(target),
            phase: Some(v1::ReceiptPhase::Rejected as i32),
            revision: current_revision,
            issue: Some(v1::Issue {
                code: Some(code as i32),
                current_revision: (code == IssueCode::RevisionConflict).then_some(current_revision),
                winner,
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_manual_route_switch(
    tx: &mut Tx,
    agent_id: &str,
    target_route: v1::RouteTarget,
    account_key: &str,
    context_policy: ContextPolicy,
    mode: RouteExecutionMode,
    existing_pin: Option<&v1::Pin>,
    cur_gen: u64,
    reason: &str,
) -> Result<v1::Pin, crate::error::Rejection> {
    if let Some(lease) = existing_pin.and_then(|pin| pin.inference_slot_lease_id.clone()) {
        crate::remote::enqueue_slot_release(tx, agent_id, &lease);
    }
    let next = install_pin(
        tx,
        agent_id,
        target_route,
        account_key,
        cur_gen + 1,
        RouteEventKind::ManualSwitch,
        None,
        reason,
    );
    if mode == RouteExecutionMode::RemoteInferenceLocalExecution {
        crate::remote::enqueue_slot_reservation(tx, agent_id, &next);
    }
    emit_handoff_transcript(
        tx,
        agent_id,
        existing_pin,
        &next,
        HandoffReason::Manual,
        context_policy,
    );
    let superseded = tx.internal().agents.get_mut(agent_id).and_then(|meta| {
        meta.failback_pending = false;
        meta.pending_route.take()
    });
    if let Some(pending) = superseded {
        settle_pending_route_rejected(
            tx,
            agent_id,
            pending,
            IssueCode::RevisionConflict,
            next.generation,
            next.r#ref.clone(),
        )?;
    }
    Ok(next)
}

pub(crate) fn pin_initial_route(
    tx: &mut Tx,
    agent_id: &str,
    route: &v1::RouteTarget,
) -> Result<v1::Pin, crate::error::Rejection> {
    let exec_env = tx
        .get::<v1::Agent>(agent_id)
        .map(|agent| agent.execution_environment_id.clone())
        .filter(|env| !env.is_empty())
        .unwrap_or_else(|| tx.env.to_owned());
    if route.model_key.is_empty() {
        return Err(invalid());
    }
    let mode = validate_route(route, &exec_env)?;
    let account_key = resolve_route_account(tx, route, None)?;
    let pin = install_pin(
        tx,
        agent_id,
        route.clone(),
        &account_key,
        1,
        RouteEventKind::Pinned,
        None,
        "initial_route",
    );
    if mode == RouteExecutionMode::RemoteInferenceLocalExecution {
        crate::remote::enqueue_slot_reservation(tx, agent_id, &pin);
    }
    let mission_id = mission_of_agent(tx.state(), agent_id).unwrap_or_default();
    let role_key = tx
        .get::<v1::Agent>(agent_id)
        .map(|agent| agent.role_key.clone())
        .unwrap_or_default();
    if let Some(policy) = resolve_policy(tx.state(), &mission_id, &role_key, &route.pool_key)
        && let Some(meta) = tx.internal().agents.get_mut(agent_id)
    {
        meta.policy_id = Some(policy_id(&policy));
    }
    Ok(pin)
}

pub(crate) fn set_agent_route(tx: &mut Tx, request: &v1::SetAgentRouteRequest) -> Decision {
    let agent = tx
        .get::<v1::Agent>(&request.agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let target_route = request.target_route.clone().ok_or_else(invalid)?;
    let exec_env = if agent.execution_environment_id.is_empty() {
        tx.env.to_owned()
    } else {
        agent.execution_environment_id.clone()
    };
    if target_route.model_key.is_empty() {
        return Err(invalid());
    }
    let mode = validate_route(&target_route, &exec_env)?;
    let context_policy: ContextPolicy = enum_field("context_policy", request.context_policy)?;
    let apply_timing: RouteApplyTiming = enum_field("apply_timing", request.apply_timing)?;
    let existing_pin = tx.get::<v1::Pin>(&request.agent_id).cloned();
    let cur_gen = existing_pin.as_ref().map_or(0, |pin| pin.generation);
    if request.expected_generation != cur_gen {
        let mut rejection = revision_conflict(cur_gen);
        if let Some(winner) = existing_pin.as_ref().and_then(|pin| pin.r#ref.clone()) {
            rejection = rejection.with_winner(winner);
        }
        return Err(rejection);
    }
    let account_key =
        resolve_route_account(tx, &target_route, request.target_account_key.as_deref())?;
    let turn_settled = tx
        .internal_ref()
        .agents
        .get(&request.agent_id)
        .is_some_and(|meta| meta.turn_settled);
    let mid_turn = agent_state(&agent) == Some(AgentState::Running) && !turn_settled;
    match apply_timing {
        RouteApplyTiming::NextTurn if mid_turn => {
            let command_id = tx
                .request_id
                .map(str::to_owned)
                .or_else(|| request.meta.as_ref().map(|m| m.client_request_id.clone()))
                .unwrap_or_default();
            let target_bytes = request
                .meta
                .as_ref()
                .and_then(|m| m.target.as_ref())
                .map(Message::encode_to_vec)
                .unwrap_or_default();
            let actor = tx.actor.to_owned();
            let device_id = (!tx.device.is_empty())
                .then(|| tx.device.to_owned())
                .or_else(|| request.meta.as_ref().map(|m| m.device_id.clone()))
                .unwrap_or_default();
            let replaced = tx
                .internal()
                .agents
                .entry(request.agent_id.clone())
                .or_default()
                .pending_route
                .replace(PendingRouteSwitch {
                    route_bytes: target_route.encode_to_vec(),
                    account_key: request.target_account_key.clone(),
                    context_policy: context_policy as i32,
                    requested_generation: cur_gen,
                    command_id,
                    actor,
                    device_id,
                    target_bytes,
                });
            if let Some(previous) = replaced {
                settle_pending_route_rejected(
                    tx,
                    &request.agent_id,
                    previous,
                    IssueCode::RevisionConflict,
                    cur_gen,
                    existing_pin.as_ref().and_then(|pin| pin.r#ref.clone()),
                )?;
            }
            Ok(Accepted::intent(
                cur_gen,
                existing_pin.and_then(|pin| pin.r#ref),
            ))
        }
        RouteApplyTiming::Immediate if !turn_reconciled(tx, &request.agent_id)? => {
            Err(issue(IssueCode::OwnershipUncertain))
        }
        RouteApplyTiming::NextTurn | RouteApplyTiming::Immediate => {
            let next = apply_manual_route_switch(
                tx,
                &request.agent_id,
                target_route,
                &account_key,
                context_policy,
                mode,
                existing_pin.as_ref(),
                cur_gen,
                "manual_switch",
            )?;
            Ok(Accepted::completed(next.generation, next.r#ref))
        }
    }
}

pub(crate) fn release_pin(
    tx: &mut Tx,
    agent_id: &str,
    kind: RouteEventKind,
    reason: &str,
) -> Result<(), crate::error::Rejection> {
    let Some(pin) = tx.remove::<v1::Pin>(agent_id) else {
        return Ok(());
    };
    if let Some(pending) = tx
        .internal()
        .agents
        .get_mut(agent_id)
        .and_then(|meta| meta.pending_route.take())
    {
        settle_pending_route_rejected(
            tx,
            agent_id,
            pending,
            IssueCode::GateBlocked,
            pin.generation,
            None,
        )?;
    }
    new_route_event(
        tx,
        agent_id,
        pin.generation,
        kind,
        Some(&pin),
        None,
        None,
        reason,
    );
    complete_pending_disconnect(tx, &pin.account_key)?;
    Ok(())
}

/// Explicit account slots plus unresolved remote reservations recorded against this account.
fn in_flight_reservations(tx: &Tx, account_key: &str) -> u64 {
    let explicit = tx
        .internal_ref()
        .accounts
        .get(account_key)
        .map(|meta| u64::from(meta.in_flight_reservations))
        .unwrap_or(0);
    let pending_remote = tx
        .internal_ref()
        .inference_reservations
        .values()
        .filter(|reservation| reservation.account_key == account_key)
        .count() as u64;
    explicit + pending_remote
}

pub(crate) fn reserve_account_slot(
    tx: &mut Tx,
    account_key: &str,
) -> Result<u32, crate::error::Rejection> {
    let account = tx
        .get::<v1::Account>(account_key)
        .cloned()
        .ok_or_else(not_found)?;
    if account_status(&account) != Some(Status::AccountStatusActive) {
        return Err(issue(IssueCode::GateBlocked));
    }
    let meta = tx
        .internal()
        .accounts
        .entry(account_key.to_owned())
        .or_default();
    meta.in_flight_reservations += 1;
    Ok(meta.in_flight_reservations)
}

pub(crate) fn release_account_reservation(
    tx: &mut Tx,
    account_key: &str,
) -> Result<u32, crate::error::Rejection> {
    let remaining = {
        let meta = tx
            .internal()
            .accounts
            .get_mut(account_key)
            .ok_or_else(not_found)?;
        meta.in_flight_reservations = meta.in_flight_reservations.saturating_sub(1);
        meta.in_flight_reservations
    };
    complete_pending_disconnect(tx, account_key)?;
    Ok(remaining)
}

pub(crate) fn complete_pending_disconnect(
    tx: &mut Tx,
    account_key: &str,
) -> Result<(), crate::error::Rejection> {
    let Some(mut account) = tx.get::<v1::Account>(account_key).cloned() else {
        return Ok(());
    };
    let pending = account
        .pending_status
        .and_then(|raw| Status::try_from(raw).ok());
    if pending == Some(Status::AccountStatusDisconnected)
        && pin_count(tx.state(), account_key) == 0
        && in_flight_reservations(tx, account_key) == 0
    {
        account.status = Some(Status::AccountStatusDisconnected as i32);
        account.pending_status = None;
        bump(&mut account.r#ref);
        tx.put(account);
    }
    Ok(())
}

fn turn_reconciled(tx: &Tx, agent_id: &str) -> Result<bool, crate::error::Rejection> {
    if tx
        .get::<v1::Agent>(agent_id)
        .is_some_and(|agent| agent.overlay.is_some())
    {
        return Ok(false);
    }
    let unsettled_effects: i64 = tx
        .sql
        .query_row(
            "SELECT COUNT(*) FROM effect_ledger WHERE target_kind = 'agents' AND target_id = ?1 AND state = 'claimed'",
            params![agent_id],
            |row| row.get(0),
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    if unsettled_effects > 0 {
        return Ok(false);
    }
    let reattach_prefix = format!("reattach:{agent_id}:");
    let pending_reattach: i64 = tx
        .sql
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE kind = 'reattach' AND state != 'done' AND substr(intent_key, 1, length(?1)) = ?1",
            params![reattach_prefix],
            |row| row.get(0),
        )
        .map_err(|_| issue(IssueCode::Unsupported))?;
    if pending_reattach > 0 {
        return Ok(false);
    }
    let generation = tx.get::<v1::Pin>(agent_id).map(|pin| pin.generation);
    let pending_slot = tx
        .internal_ref()
        .inference_reservations
        .values()
        .any(|r| r.agent_id == agent_id && Some(r.pin_generation) == generation);
    Ok(!pending_slot)
}

/// Advances `turn_generation` on continuation while preserving `turn_id` for effect-ledger idempotency.
pub(crate) fn continue_turn(tx: &mut Tx, agent_id: &str) {
    let fallback_turn = tx.internal_ref().agents.get(agent_id).and_then(|meta| {
        meta.turn_id
            .is_empty()
            .then(|| format!("turn-{agent_id}-1"))
    });
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        if let Some(turn_id) = fallback_turn {
            meta.turn_id = turn_id;
        }
        meta.turn_generation += 1;
        meta.turn_settled = false;
    }
}

/// A manual migration point: the turn ended affirmatively and nothing it started is still open.
fn turn_safe(tx: &Tx, agent_id: &str) -> Result<bool, crate::error::Rejection> {
    let settled = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .is_some_and(|meta| meta.turn_settled);
    Ok(settled && turn_reconciled(tx, agent_id)?)
}

pub(crate) fn spawn(tx: &mut Tx, request: &v1::SpawnRequest) -> Decision {
    let target = target(&request.meta)?.clone();
    let mut parent = tx
        .get::<v1::Agent>(&request.parent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let parent_mission = mission_of_agent(tx.state(), &request.parent_id).ok_or_else(not_found)?;
    let mission_id = match target.mission_id.as_deref().filter(|id| !id.is_empty()) {
        Some(explicit) => {
            if tx.get::<v1::Mission>(explicit).is_none() {
                return Err(not_found());
            }
            if explicit != parent_mission {
                return Err(invalid());
            }
            explicit.to_owned()
        }
        None => parent_mission,
    };
    let mission = tx
        .get::<v1::Mission>(&mission_id)
        .cloned()
        .ok_or_else(not_found)?;
    if pause_phase(&mission) != v1::PausePhase::Live || mission.archived {
        return Err(issue(IssueCode::GateBlocked));
    }
    let owner = tx
        .internal_ref()
        .missions
        .get(&mission_id)
        .map(|meta| meta.owner_environment_id.clone())
        .unwrap_or_else(|| tx.env.to_owned());
    if owner != tx.env {
        return Err(issue(IssueCode::OwnershipUncertain));
    }
    if request.role_key.is_empty() {
        return Err(invalid());
    }
    let stages = request
        .stages_ref
        .clone()
        .filter(|r| !r.id.is_empty())
        .or_else(|| parent.stage_ref.clone())
        .unwrap_or_else(|| tx.make_ref("stages", "guided", 1));
    if let Some(wave_id) = &request.wave_id
        && tx.get::<v1::Wave>(wave_id).is_none()
    {
        return Err(not_found());
    }
    let pool_hint = request
        .route_ref
        .as_ref()
        .filter(|r| matches!(r.kind.as_str(), "pool" | "pools"))
        .map(|r| r.id.clone())
        .unwrap_or_default();
    let policy = resolve_policy(tx.state(), &mission_id, &request.role_key, &pool_hint);
    let now = now_ms(tx);
    let exec_env = tx.env.to_owned();
    let mut chosen: Option<(u64, v1::RouteTarget, String)> = None;
    if let Some(policy) = &policy {
        let active = tx
            .internal_ref()
            .policy_active_ordinal
            .get(&policy_id(policy))
            .copied()
            .unwrap_or(0);
        for candidate in policy_routes(tx.state(), policy) {
            if candidate.ordinal < active || validate_route(&candidate.route, &exec_env).is_err() {
                continue;
            }
            let switch_allowed = candidate.ordinal == 0
                || candidate.ordinal == active
                || candidate.trigger.on_macro_quota
                || candidate.trigger.on_provider_outage_after_secs.is_some();
            if !switch_allowed {
                continue;
            }
            if let Some(account) =
                ranked_accounts(tx.state(), &candidate.route.pool_key, now).first()
            {
                chosen = Some((candidate.ordinal, candidate.route.clone(), account.clone()));
                break;
            }
        }
    } else if !pool_hint.is_empty() {
        let pool = tx
            .get::<v1::Pool>(&pool_hint)
            .cloned()
            .ok_or_else(not_found)?;
        let model_key = tx
            .rows::<v1::Model>()
            .values()
            .find(|m| m.harness_key == pool.harness_key)
            .map(|m| m.model_key.clone())
            .unwrap_or_default();
        let route = v1::RouteTarget {
            environment_id: exec_env.clone(),
            harness_key: pool.harness_key.clone(),
            model_key,
            pool_key: pool_hint.clone(),
            effort_key: None,
            execution_mode: Some(RouteExecutionMode::LocalExecution as i32),
        };
        if let Some(account) = ranked_accounts(tx.state(), &pool_hint, now).first() {
            chosen = Some((0, route, account.clone()));
        }
    } else if let Some(parent_route) = tx
        .get::<v1::Pin>(&request.parent_id)
        .and_then(|pin| pin.route.clone())
    {
        validate_route(&parent_route, &exec_env)?;
        if let Some(account) = ranked_accounts(tx.state(), &parent_route.pool_key, now).first() {
            chosen = Some((0, parent_route, account.clone()));
        }
    } else {
        return Err(invalid());
    }

    let agent_id = tx.next_id("agent");
    let state = if chosen.is_some() {
        AgentState::Running
    } else {
        AgentState::Queued
    };
    let agent = v1::Agent {
        r#ref: Some(tx.make_ref("agents", &agent_id, 1)),
        parent_id: Some(request.parent_id.clone()),
        thread_id: format!("thread-{agent_id}"),
        title: request.role_key.clone(),
        role_key: request.role_key.clone(),
        state: Some(state as i32),
        overlay: None,
        pin_ref: None,
        stage_ref: Some(stages),
        child_count: 0,
        wave_id: request.wave_id.clone(),
        execution_environment_id: exec_env,
    };
    let result = agent.r#ref.clone();
    tx.internal().agent_ordinal += 1;
    let ordinal = tx.internal_ref().agent_ordinal;
    tx.internal().agents.insert(
        agent_id.clone(),
        AgentMeta {
            mission_id: mission_id.clone(),
            turn_id: format!("turn-{agent_id}-1"),
            policy_id: policy.as_ref().map(policy_id),
            route_ordinal: chosen.as_ref().map(|c| c.0).unwrap_or_default(),
            ordinal,
            turn_settled: chosen.is_none(),
            ..Default::default()
        },
    );
    tx.put(agent);
    parent.child_count += 1;
    bump(&mut parent.r#ref);
    tx.put(parent);
    if let Some((_, route, account)) = chosen {
        install_pin(
            tx,
            &agent_id,
            route,
            &account,
            1,
            RouteEventKind::Pinned,
            None,
            "launch",
        );
    }
    refresh_mission(tx, &mission_id);
    Ok(Accepted::intent(1, result))
}

fn set_overlay(tx: &mut Tx, agent_id: &str, error: &v1::ProviderError) {
    let Some(mut agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return;
    };
    if !matches!(
        agent_state(&agent),
        Some(AgentState::Running | AgentState::Waiting | AgentState::Queued)
    ) {
        return;
    }
    let attempt = agent.overlay.as_ref().map(|o| o.attempt).unwrap_or(0) + 1;
    let since = agent
        .overlay
        .as_ref()
        .and_then(|o| o.since)
        .unwrap_or_else(|| ts(tx.now));
    let next_probe = tx.now
        + chrono::Duration::milliseconds(
            error
                .retry_after_ms
                .map(|ms| ms as i64)
                .unwrap_or(1_000 * (1 << attempt.min(6)) as i64),
        );
    agent.overlay = Some(v1::ReconnectingOverlay {
        error: Some(error.clone()),
        attempt,
        since: Some(since),
        next_probe_at: Some(ts(next_probe)),
        last_ok: agent.overlay.as_ref().and_then(|o| o.last_ok),
        recovery_id: format!("reconnect-{agent_id}"),
    });
    bump(&mut agent.r#ref);
    tx.put(agent);
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.reconnect_attempts = attempt;
    }
}

fn clear_overlay(tx: &mut Tx, agent_id: &str) {
    let Some(mut agent) = tx.get::<v1::Agent>(agent_id).cloned() else {
        return;
    };
    if agent.overlay.is_none() {
        return;
    }
    agent.overlay = None;
    bump(&mut agent.r#ref);
    tx.put(agent);
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.reconnect_attempts = 0;
    }
}

/// Tier 1 (another healthy account in the same pool) then Tier 2 (the policy chain in order).
pub(crate) fn rollover(
    tx: &mut Tx,
    agent_id: &str,
    cause: Option<ErrorClass>,
    reason: &str,
) -> Result<Option<v1::Pin>, crate::error::Rejection> {
    let pin = tx.get::<v1::Pin>(agent_id).cloned().ok_or_else(not_found)?;
    let route = pin.route.clone().unwrap_or_default();
    let current_account = pin.account_key.clone();
    let now = now_ms(tx);
    let tier1 = ranked_accounts(tx.state(), &route.pool_key, now)
        .into_iter()
        .find(|account| *account != current_account);
    if let Some(account) = tier1 {
        let next = install_pin(
            tx,
            agent_id,
            route,
            &account,
            pin.generation + 1,
            RouteEventKind::Rollover,
            cause,
            &format!("tier1_pool_rollover:{reason}"),
        );
        return Ok(Some(next));
    }
    let meta = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .cloned()
        .unwrap_or_default();
    let policy = meta
        .policy_id
        .as_ref()
        .and_then(|id| tx.get::<v1::FallbackPolicy>(id).cloned());
    let exec_env = tx
        .get::<v1::Agent>(agent_id)
        .map(|agent| agent.execution_environment_id.clone())
        .unwrap_or_else(|| tx.env.to_owned());
    if let Some(policy) = policy {
        for candidate in policy_routes(tx.state(), &policy) {
            if candidate.ordinal <= meta.route_ordinal {
                continue;
            }
            let triggered = match cause {
                Some(ErrorClass::MacroQuotaExhausted) => candidate.trigger.on_macro_quota,
                Some(ErrorClass::ProviderOutage) => {
                    candidate.trigger.on_provider_outage_after_secs.is_some()
                }
                Some(_) => false,
                None => true,
            };
            if !triggered {
                continue;
            }
            let Ok(mode) = validate_route(&candidate.route, &exec_env) else {
                continue;
            };
            let Some(account) = ranked_accounts(tx.state(), &candidate.route.pool_key, now)
                .into_iter()
                .next()
            else {
                continue;
            };
            let next = install_pin(
                tx,
                agent_id,
                candidate.route.clone(),
                &account,
                pin.generation + 1,
                RouteEventKind::Rollover,
                cause,
                &format!("tier2_fallback_chain:{reason}"),
            );
            if mode == RouteExecutionMode::RemoteInferenceLocalExecution {
                crate::remote::enqueue_slot_reservation(tx, agent_id, &next);
            }
            if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
                meta.route_ordinal = candidate.ordinal;
            }
            let policy_key = policy_id(&policy);
            let active = tx
                .internal()
                .policy_active_ordinal
                .entry(policy_key)
                .or_insert(0);
            *active = (*active).max(candidate.ordinal);
            return Ok(Some(next));
        }
    }
    set_agent_state(tx, agent_id, AgentState::Queued);
    Ok(None)
}

/// Applies one classified provider error observed on the agent's pin `observed_generation`.
pub(crate) fn report_provider_error(
    tx: &mut Tx,
    agent_id: &str,
    observed_generation: u64,
    error: &v1::ProviderError,
) -> Result<ErrorOutcome, crate::error::Rejection> {
    let class: ErrorClass = enum_field("error.class", error.class)?;
    let pin = tx.get::<v1::Pin>(agent_id).cloned().ok_or_else(not_found)?;
    if pin.generation != observed_generation {
        return Ok(ErrorOutcome::Stale);
    }
    let account_key = pin.account_key.clone();
    let now = now_ms(tx);
    let reaction = react(class);
    let mut next_pin = None;
    match class {
        ErrorClass::TransientNetwork => set_overlay(tx, agent_id, error),
        ErrorClass::ProviderOutage => {
            set_overlay(tx, agent_id, error);
            let since = {
                let meta = tx
                    .internal()
                    .accounts
                    .entry(account_key.clone())
                    .or_default();
                *meta.outage_since_ms.get_or_insert(now)
            };
            let threshold = tx
                .internal_ref()
                .agents
                .get(agent_id)
                .and_then(|meta| meta.policy_id.clone())
                .and_then(|id| tx.get::<v1::FallbackPolicy>(&id).cloned())
                .and_then(|policy| policy.trigger.and_then(|t| t.on_provider_outage_after_secs));
            if let Some(secs) = threshold {
                let effective_secs = secs.clamp(
                    akort_proto::MIN_OUTAGE_FAILOVER_SECS,
                    akort_proto::MAX_OUTAGE_FAILOVER_SECS,
                );
                let threshold_ms = i64::try_from(effective_secs)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1_000);
                if now.saturating_sub(since) >= threshold_ms {
                    next_pin = rollover(tx, agent_id, Some(class), "provider_error")?;
                    clear_overlay(tx, agent_id);
                }
            }
        }
        ErrorClass::MicroRateLimit => {
            set_overlay(tx, agent_id, error);
            let meta = tx.internal().accounts.entry(account_key).or_default();
            aimd_halve(meta);
            meta.retry_after_until_ms = error.retry_after_ms.map(|ms| now + ms as i64);
        }
        ErrorClass::MacroQuotaExhausted => {
            let Some(resets_at) = error.resets_at else {
                set_overlay(tx, agent_id, error);
                return Ok(ErrorOutcome::Applied {
                    reaction: Reaction::Reconnecting,
                    pin: None,
                });
            };
            if let Some(mut account) = tx.get::<v1::Account>(&account_key).cloned() {
                if account_status(&account) == Some(Status::AccountStatusActive) {
                    account.status = Some(Status::AccountStatusCooldown as i32);
                }
                account.resets_at = Some(resets_at);
                bump(&mut account.r#ref);
                tx.put(account);
            }
            next_pin = rollover(tx, agent_id, Some(class), "provider_error")?;
            clear_overlay(tx, agent_id);
        }
        ErrorClass::SessionLost => {
            let turn = tx
                .internal_ref()
                .agents
                .get(agent_id)
                .map(|meta| meta.turn_id.clone())
                .unwrap_or_default();
            tx.enqueue(
                format!("reattach:{agent_id}:{}:{turn}", pin.generation),
                "reattach",
                ("agents", agent_id),
                Vec::new(),
            );
            clear_overlay(tx, agent_id);
        }
        ErrorClass::FatalConfig => {}
    }
    if let Some(mission_id) = mission_of_agent(tx.state(), agent_id) {
        refresh_mission(tx, &mission_id);
    }
    Ok(ErrorOutcome::Applied {
        reaction,
        pin: next_pin.map(Box::new),
    })
}

/// One unhealthy → healthy edge for an account: clear overlays, restore cooled accounts past reset
/// and apply each affected policy's failback mode. Never moves a healthy replacement pin.
pub(crate) fn report_green(
    tx: &mut Tx,
    account_key: &str,
) -> Result<Vec<String>, crate::error::Rejection> {
    let mut account = tx
        .get::<v1::Account>(account_key)
        .cloned()
        .ok_or_else(not_found)?;
    account.health = Some(AccountHealth::Healthy as i32);
    account.measured_at = Some(ts(tx.now));
    let reset_passed = account
        .resets_at
        .as_ref()
        .and_then(from_ts)
        .is_none_or(|reset| reset <= tx.now);
    if account_status(&account) == Some(Status::AccountStatusCooldown) && reset_passed {
        account.status = Some(Status::AccountStatusActive as i32);
        account.resets_at = None;
        let expired_quotas: Vec<v1::QuotaWindow> = tx
            .rows::<v1::QuotaWindow>()
            .values()
            .filter(|quota| {
                quota.account_key == account_key
                    && quota
                        .resets_at
                        .as_ref()
                        .and_then(from_ts)
                        .is_none_or(|reset| reset <= tx.now)
            })
            .cloned()
            .collect();
        for mut quota in expired_quotas {
            quota.used_fraction = 0.0;
            quota.measured_at = Some(ts(tx.now));
            bump(&mut quota.r#ref);
            tx.put(quota);
        }
    }
    let active_after = account_status(&account) == Some(Status::AccountStatusActive);
    let harness_key = account.harness_key.clone();
    bump(&mut account.r#ref);
    tx.put(account);
    if let Some(meta) = tx.internal().accounts.get_mut(account_key) {
        meta.outage_since_ms = None;
    }
    let pinned: Vec<String> = tx
        .rows::<v1::Pin>()
        .values()
        .filter(|pin| pin.account_key == account_key)
        .map(|pin| pin.agent_id.clone())
        .collect();
    for agent_id in &pinned {
        clear_overlay(tx, agent_id);
    }
    if !active_after {
        return Ok(Vec::new());
    }
    let pool_key = tx
        .internal_ref()
        .accounts
        .get(account_key)
        .map(|meta| meta.pool_key.clone())
        .unwrap_or_default();
    let policies: Vec<v1::FallbackPolicy> = tx
        .rows::<v1::FallbackPolicy>()
        .values()
        .filter(|policy| {
            policy.primary.as_ref().is_some_and(|primary| {
                primary.pool_key == pool_key && primary.harness_key == harness_key
            })
        })
        .cloned()
        .collect();
    let mut failed_back = Vec::new();
    for policy in policies {
        let id = policy_id(&policy);
        let active = tx
            .internal_ref()
            .policy_active_ordinal
            .get(&id)
            .copied()
            .unwrap_or(0);
        if active == 0 {
            continue;
        }
        match failback_mode(&policy) {
            FailbackPolicy::FailbackNewAgentsImmediately => {
                tx.internal().policy_active_ordinal.insert(id.clone(), 0);
                failed_back.push(id);
            }
            FailbackPolicy::FailbackNextTurn => {
                tx.internal().policy_active_ordinal.insert(id.clone(), 0);
                for meta in tx.internal().agents.values_mut() {
                    if meta.policy_id.as_deref() == Some(id.as_str()) && meta.route_ordinal > 0 {
                        meta.failback_pending = true;
                    }
                }
                failed_back.push(id);
            }
            FailbackPolicy::FailbackManual => {}
        }
    }
    Ok(failed_back)
}

fn move_to_primary(
    tx: &mut Tx,
    agent_id: &str,
    reason: &str,
) -> Result<v1::Pin, crate::error::Rejection> {
    let pin = tx.get::<v1::Pin>(agent_id).cloned().ok_or_else(not_found)?;
    let meta = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .cloned()
        .unwrap_or_default();
    let policy = meta
        .policy_id
        .as_ref()
        .and_then(|id| tx.get::<v1::FallbackPolicy>(id).cloned())
        .ok_or_else(invalid)?;
    let primary = policy.primary.clone().ok_or_else(invalid)?;
    let account = ranked_accounts(tx.state(), &primary.pool_key, now_ms(tx))
        .into_iter()
        .next()
        .ok_or_else(|| issue(IssueCode::GateBlocked))?;
    if let Some(lease) = pin.inference_slot_lease_id.clone() {
        crate::remote::enqueue_slot_release(tx, agent_id, &lease);
    }
    let next = install_pin(
        tx,
        agent_id,
        primary,
        &account,
        pin.generation + 1,
        RouteEventKind::Failback,
        None,
        reason,
    );
    if let Some(meta) = tx.internal().agents.get_mut(agent_id) {
        meta.route_ordinal = 0;
        meta.failback_pending = false;
    }
    Ok(next)
}

/// Records the end of `(turn_id, turn_generation)` on `pin_generation`; stale attempts or pins are rejected.
pub(crate) fn turn_boundary(
    tx: &mut Tx,
    agent_id: &str,
    turn_id: &str,
    turn_generation: u64,
    pin_generation: u64,
) -> Result<Option<v1::Pin>, crate::error::Rejection> {
    let meta = tx
        .internal_ref()
        .agents
        .get(agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    let existing_pin = tx.get::<v1::Pin>(agent_id).cloned();
    let generation = existing_pin.as_ref().map(|pin| pin.generation);
    if turn_id.is_empty()
        || meta.turn_id != turn_id
        || turn_generation == 0
        || meta.turn_generation != turn_generation
        || generation != Some(pin_generation)
    {
        return Err(issue(IssueCode::StaleTurn));
    }
    if !turn_reconciled(tx, agent_id)? {
        return Err(issue(IssueCode::OwnershipUncertain));
    }
    if !meta.turn_settled
        && let Some(meta) = tx.internal().agents.get_mut(agent_id)
    {
        meta.turn_settled = true;
    }
    let pending_route = tx
        .internal()
        .agents
        .get_mut(agent_id)
        .and_then(|meta| meta.pending_route.take());
    if let Some(pending) = pending_route {
        if pending.requested_generation != pin_generation {
            settle_pending_route_rejected(
                tx,
                agent_id,
                pending,
                IssueCode::RevisionConflict,
                pin_generation,
                existing_pin.as_ref().and_then(|pin| pin.r#ref.clone()),
            )?;
        } else {
            let exec_env = tx
                .get::<v1::Agent>(agent_id)
                .map(|agent| agent.execution_environment_id.clone())
                .filter(|env| !env.is_empty())
                .unwrap_or_else(|| tx.env.to_owned());
            let resolved = v1::RouteTarget::decode(pending.route_bytes.as_slice())
                .ok()
                .filter(|route| !route.model_key.is_empty())
                .and_then(|target_route| {
                    let mode = validate_route(&target_route, &exec_env).ok()?;
                    let account_key =
                        resolve_route_account(tx, &target_route, pending.account_key.as_deref())
                            .ok()?;
                    Some((target_route, mode, account_key))
                });
            if let Some((target_route, mode, account_key)) = resolved {
                let context_policy =
                    ContextPolicy::try_from(pending.context_policy).unwrap_or(ContextPolicy::Keep);
                let next = apply_manual_route_switch(
                    tx,
                    agent_id,
                    target_route,
                    &account_key,
                    context_policy,
                    mode,
                    existing_pin.as_ref(),
                    pin_generation,
                    "manual_switch_next_turn",
                )?;
                settle_pending_route_completed(tx, agent_id, pending, &next)?;
                return Ok(Some(next));
            }
            settle_pending_route_rejected(
                tx,
                agent_id,
                pending,
                IssueCode::GateBlocked,
                pin_generation,
                existing_pin.as_ref().and_then(|pin| pin.r#ref.clone()),
            )?;
        }
    }
    if !meta.failback_pending {
        return Ok(None);
    }
    move_to_primary(tx, agent_id, "failback_next_turn").map(Some)
}

pub(crate) fn failback(tx: &mut Tx, request: &v1::FailbackRequest) -> Decision {
    let agent_id = required(target(&request.meta)?.entity_id.as_ref())?;
    let pin = tx
        .get::<v1::Pin>(&agent_id)
        .cloned()
        .ok_or_else(not_found)?;
    if pin.generation != request.pin_generation {
        return Err(revision_conflict(pin.generation));
    }
    if !turn_safe(tx, &agent_id)? {
        return Err(issue(IssueCode::OwnershipUncertain));
    }
    let next = move_to_primary(tx, &agent_id, "failback_manual")?;
    if let Some(policy_id) = tx
        .internal_ref()
        .agents
        .get(&agent_id)
        .and_then(|meta| meta.policy_id.clone())
    {
        tx.internal().policy_active_ordinal.insert(policy_id, 0);
    }
    Ok(Accepted::completed(next.generation, next.r#ref))
}

pub(crate) fn advance_congestion_window(
    tx: &mut Tx,
    account_key: &str,
) -> Result<u32, crate::error::Rejection> {
    let meta = tx
        .internal()
        .accounts
        .get_mut(account_key)
        .ok_or_else(not_found)?;
    aimd_grow(meta);
    Ok(meta.aimd_window)
}

pub(crate) fn connect_account(tx: &mut Tx, request: &v1::ConnectAccountRequest) -> Decision {
    let profile = request.host_profile_ref.clone().ok_or_else(invalid)?;
    let harness_key = profile.kind.clone();
    let account_key = profile.id.clone();
    if harness_key.is_empty() || account_key.is_empty() {
        return Err(invalid());
    }
    let mut harness = tx
        .get::<v1::Harness>(&harness_key)
        .cloned()
        .ok_or_else(not_found)?;
    let requested_pool = target(&request.meta)?
        .entity_id
        .clone()
        .filter(|pool| !pool.is_empty());
    let pool_key = requested_pool
        .clone()
        .unwrap_or_else(|| format!("{harness_key}-default"));
    if let Some(pool) = tx.get::<v1::Pool>(&pool_key)
        && pool.harness_key != harness_key
    {
        return Err(invalid());
    }
    let entity = account_key;
    let mut account = match tx.get::<v1::Account>(&entity).cloned() {
        Some(existing) => {
            if existing.harness_key != harness_key {
                return Err(invalid());
            }
            if let Some(req_pool) = requested_pool.as_deref()
                && tx
                    .internal_ref()
                    .accounts
                    .get(&entity)
                    .is_some_and(|meta| !meta.pool_key.is_empty() && meta.pool_key != req_pool)
            {
                return Err(invalid());
            }
            let status = account_status(&existing);
            if !matches!(
                status,
                Some(Status::AccountStatusDisconnected | Status::AccountStatusActive)
            ) {
                return Err(issue(IssueCode::GateBlocked));
            }
            if let Some(meta) = tx.internal().accounts.get_mut(&entity) {
                meta.outage_since_ms = None;
                meta.retry_after_until_ms = None;
            }
            existing
        }
        None => {
            harness.account_count += 1;
            bump(&mut harness.r#ref);
            tx.put(harness);
            let mut pool = tx
                .get::<v1::Pool>(&pool_key)
                .cloned()
                .unwrap_or_else(|| v1::Pool {
                    r#ref: Some(tx.make_ref("pools", &pool_key, 0)),
                    pool_key: pool_key.clone(),
                    harness_key: harness_key.clone(),
                    label: pool_key.clone(),
                    account_count: 0,
                });
            pool.account_count += 1;
            bump(&mut pool.r#ref);
            tx.put(pool);
            tx.internal().accounts.insert(
                entity.clone(),
                AccountMeta {
                    pool_key: pool_key.clone(),
                    aimd_window: DEFAULT_ACCOUNT_CAPACITY,
                    aimd_capacity: DEFAULT_ACCOUNT_CAPACITY,
                    ..Default::default()
                },
            );
            v1::Account {
                r#ref: Some(tx.make_ref("accounts", &entity, 0)),
                harness_key: harness_key.clone(),
                label: entity.clone(),
                ..Default::default()
            }
        }
    };
    account.status = Some(Status::AccountStatusActive as i32);
    account.pending_status = None;
    account.health = Some(AccountHealth::Unknown as i32);
    account.measured_at = None;
    let rev = bump(&mut account.r#ref);
    let result = account.r#ref.clone();
    tx.put(account);
    Ok(Accepted::completed(rev, result))
}

fn validate_fallback_entries(
    entries: &[v1::FallbackEntry],
    env: &str,
) -> Result<(), crate::error::Rejection> {
    let mut seen_ordinals = std::collections::BTreeSet::new();
    let mut seen_routes = std::collections::BTreeSet::new();
    for entry in entries {
        let route = entry.route.as_ref().ok_or_else(invalid)?;
        validate_route(route, env)?;
        if entry.ordinal == 0 || !seen_ordinals.insert(entry.ordinal) {
            return Err(invalid());
        }
        let route_key = format!(
            "{}|{}|{}|{}",
            route.environment_id, route.harness_key, route.model_key, route.pool_key
        );
        if !seen_routes.insert(route_key) {
            return Err(invalid());
        }
        if let Some(trigger) = entry.trigger_override.as_ref() {
            akort_proto::validate_outage_failover_secs(trigger.on_provider_outage_after_secs)
                .map_err(|_| invalid())?;
        }
    }
    Ok(())
}

fn replace_fallback_entries(
    tx: &mut Tx,
    chain_id: &str,
    entries: Vec<v1::FallbackEntry>,
    previous_rev: u64,
) -> v1::FallbackChain {
    let prefix = format!("{chain_id}/");
    let stale: Vec<String> = tx
        .rows::<v1::FallbackEntry>()
        .keys()
        .filter(|key| key.starts_with(&prefix))
        .cloned()
        .collect();
    for key in stale {
        tx.remove::<v1::FallbackEntry>(&key);
    }
    let count = entries.len() as u64;
    for mut entry in entries {
        entry.r#ref = Some(tx.make_ref(
            "fallback_entries",
            &format!("{chain_id}/{:06}", entry.ordinal),
            1,
        ));
        tx.put(entry);
    }
    v1::FallbackChain {
        r#ref: Some(tx.make_ref("fallback_chains", chain_id, previous_rev + 1)),
        entry_count: count,
    }
}

pub(crate) fn set_fallback_policy(tx: &mut Tx, request: &v1::SetFallbackPolicyRequest) -> Decision {
    let mut policy = request.policy.clone().ok_or_else(invalid)?;
    if policy.scope.is_none() {
        return Err(invalid());
    }
    let primary = policy.primary.clone().ok_or_else(invalid)?;
    validate_route(&primary, tx.env)?;
    let _: FailbackPolicy = enum_field(
        "failback",
        Some(
            policy
                .failback
                .unwrap_or(FailbackPolicy::FailbackNewAgentsImmediately as i32),
        ),
    )?;
    if let Some(trigger) = policy.trigger.as_ref() {
        akort_proto::validate_outage_failover_secs(trigger.on_provider_outage_after_secs)
            .map_err(|_| invalid())?;
    }
    let staged_entries = match &request.entries_ref {
        Some(entries_ref) => {
            let consumer = target(&request.meta)?.clone();
            let entries = crate::staging::read_rows::<v1::FallbackEntry>(
                tx,
                entries_ref,
                v1::StagePurpose::FallbackChain,
                &consumer,
            )?;
            validate_fallback_entries(&entries, tx.env)?;
            Some(entries)
        }
        None => None,
    };
    let id = ref_id(&policy.r#ref);
    let id = if id.is_empty() {
        tx.next_id("policy")
    } else {
        id
    };
    let current = tx
        .get::<v1::FallbackPolicy>(&id)
        .map(|existing| revision(&existing.r#ref))
        .unwrap_or(0);
    expect_revision(&request.meta, current)?;
    let existing_chain = tx
        .get::<v1::FallbackPolicy>(&id)
        .and_then(|existing| existing.chain.clone());
    let chain = match staged_entries {
        Some(entries) => {
            let chain_id = existing_chain
                .as_ref()
                .map(|chain| ref_id(&chain.r#ref))
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| format!("chain-{id}"));
            let prev_rev = existing_chain
                .as_ref()
                .map(|c| revision(&c.r#ref))
                .unwrap_or(0);
            replace_fallback_entries(tx, &chain_id, entries, prev_rev)
        }
        None => existing_chain.unwrap_or_else(|| v1::FallbackChain {
            r#ref: Some(tx.make_ref("fallback_chains", &format!("chain-{id}"), 1)),
            entry_count: 0,
        }),
    };
    policy.r#ref = Some(tx.make_ref("policies", &id, current + 1));
    policy.chain = Some(chain);
    policy.failback = Some(
        policy
            .failback
            .unwrap_or(FailbackPolicy::FailbackNewAgentsImmediately as i32),
    );
    let result = policy.r#ref.clone();
    tx.put(policy);
    Ok(Accepted::completed(current + 1, result))
}

pub(crate) fn set_fallback_chain(
    tx: &mut Tx,
    policy_id: &str,
    entries: Vec<v1::FallbackEntry>,
) -> Result<v1::FallbackChain, crate::error::Rejection> {
    let mut policy = tx
        .get::<v1::FallbackPolicy>(policy_id)
        .cloned()
        .ok_or_else(not_found)?;
    validate_fallback_entries(&entries, tx.env)?;
    let chain_id = policy
        .chain
        .as_ref()
        .map(|chain| ref_id(&chain.r#ref))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| format!("chain-{policy_id}"));
    let previous = policy
        .chain
        .as_ref()
        .map(|c| revision(&c.r#ref))
        .unwrap_or(0);
    let chain = replace_fallback_entries(tx, &chain_id, entries, previous);
    policy.chain = Some(chain.clone());
    bump(&mut policy.r#ref);
    tx.put(policy);
    Ok(chain)
}

fn ensure_pins_turn_safe(tx: &Tx, pins: &[String]) -> Result<(), crate::error::Rejection> {
    let mut uncertain = 0u64;
    let mut first_uncertain = None;
    for agent_id in pins {
        if !turn_safe(tx, agent_id)? {
            uncertain += 1;
            if first_uncertain.is_none() {
                first_uncertain = tx.get::<v1::Agent>(agent_id).and_then(|a| a.r#ref.clone());
            }
        }
    }
    if uncertain > 0 {
        let mut rejection = issue(IssueCode::OwnershipUncertain).with_count(uncertain);
        if let Some(winner) = first_uncertain {
            rejection = rejection.with_winner(winner);
        }
        return Err(rejection);
    }
    Ok(())
}

fn force_migrate_pins(
    tx: &mut Tx,
    pins: Vec<String>,
    reason: &str,
) -> Result<(), crate::error::Rejection> {
    for agent_id in pins {
        if rollover(tx, &agent_id, None, reason)
            .ok()
            .flatten()
            .is_none()
        {
            set_agent_state(tx, &agent_id, AgentState::Stopped);
            release_pin(tx, &agent_id, RouteEventKind::Stopped, reason)?;
        }
        if let Some(mission_id) = mission_of_agent(tx.state(), &agent_id) {
            refresh_mission(tx, &mission_id);
        }
    }
    Ok(())
}

pub(crate) fn set_account_status(tx: &mut Tx, request: &v1::SetAccountStatusRequest) -> Decision {
    let wanted: Status = enum_field("status", request.status)?;
    let drain: AccountDrainPolicy = enum_field("drain_policy", request.drain_policy)?;
    let entity = request.account_id.clone();
    let mut account = tx
        .get::<v1::Account>(&entity)
        .cloned()
        .filter(|account| account.harness_key == request.harness_id)
        .ok_or_else(not_found)?;
    let current = account_status(&account).ok_or_else(invalid)?;
    let pins: Vec<String> = tx
        .rows::<v1::Pin>()
        .values()
        .filter(|pin| pin.account_key == entity)
        .map(|pin| pin.agent_id.clone())
        .collect();
    let healthy = account_health_admits(&account);
    match (current, wanted) {
        (Status::AccountStatusDisconnected, _) => return Err(issue(IssueCode::GateBlocked)),
        (
            Status::AccountStatusActive
            | Status::AccountStatusCooldown
            | Status::AccountStatusDraining,
            Status::AccountStatusDraining,
        ) => match drain {
            AccountDrainPolicy::AccountDrainKeepPins => {
                if current == Status::AccountStatusDraining {
                    return Err(issue(IssueCode::GateBlocked));
                }
                account.status = Some(Status::AccountStatusDraining as i32);
                account.pending_status = None;
            }
            AccountDrainPolicy::AccountDrainForceMigratePins => {
                ensure_pins_turn_safe(tx, &pins)?;
                account.status = Some(Status::AccountStatusDraining as i32);
                account.pending_status = None;
                let rev = bump(&mut account.r#ref);
                let result = account.r#ref.clone();
                tx.put(account);
                let reason = format!("force_drain:{}", tx.request_id.unwrap_or_default());
                force_migrate_pins(tx, pins, &reason)?;
                return Ok(Accepted::completed(rev, result));
            }
        },
        (
            Status::AccountStatusDraining | Status::AccountStatusDisabled,
            Status::AccountStatusActive,
        ) => {
            if !healthy {
                return Err(issue(IssueCode::GateBlocked));
            }
            account.status = Some(Status::AccountStatusActive as i32);
            account.pending_status = None;
        }
        (_, Status::AccountStatusDisabled) => {
            let reservations = in_flight_reservations(tx, &entity);
            if !pins.is_empty() || reservations > 0 {
                return Err(
                    issue(IssueCode::GateBlocked).with_count(pins.len() as u64 + reservations)
                );
            }
            account.status = Some(Status::AccountStatusDisabled as i32);
            account.pending_status = None;
        }
        (_, Status::AccountStatusDisconnected) => match drain {
            AccountDrainPolicy::AccountDrainKeepPins => {
                if pins.is_empty() && in_flight_reservations(tx, &entity) == 0 {
                    account.status = Some(Status::AccountStatusDisconnected as i32);
                    account.pending_status = None;
                } else {
                    account.status = Some(Status::AccountStatusDraining as i32);
                    account.pending_status = Some(Status::AccountStatusDisconnected as i32);
                }
            }
            AccountDrainPolicy::AccountDrainForceMigratePins => {
                ensure_pins_turn_safe(tx, &pins)?;
                account.status = Some(Status::AccountStatusDraining as i32);
                account.pending_status = Some(Status::AccountStatusDisconnected as i32);
                let rev = bump(&mut account.r#ref);
                tx.put(account);
                let reason = format!("force_disconnect:{}", tx.request_id.unwrap_or_default());
                force_migrate_pins(tx, pins, &reason)?;
                complete_pending_disconnect(tx, &entity)?;
                let final_rev = tx
                    .get::<v1::Account>(&entity)
                    .map(|a| revision(&a.r#ref))
                    .unwrap_or(rev);
                let result = tx.get::<v1::Account>(&entity).and_then(|a| a.r#ref.clone());
                return Ok(Accepted::completed(final_rev, result));
            }
        },
        (_, Status::AccountStatusCooldown) | (_, _) => return Err(issue(IssueCode::GateBlocked)),
    }
    let rev = bump(&mut account.r#ref);
    let result = account.r#ref.clone();
    tx.put(account);
    Ok(Accepted::completed(rev, result))
}

fn batch_unresolved(tx: &Tx, recovery_id: &str) -> (u64, u64) {
    let prefix = format!("{recovery_id}/");
    let (mut total, mut unresolved) = (0, 0);
    for (_, lead) in tx
        .rows::<v1::RecoveryLeadEntry>()
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
    {
        total += 1;
        if lead.unresolved {
            unresolved += 1;
        }
    }
    (total, unresolved)
}

fn touch_batch(tx: &mut Tx, recovery_id: &str) {
    let (total, unresolved) = batch_unresolved(tx, recovery_id);
    let mut batch = tx
        .get::<v1::RecoveryBatch>(recovery_id)
        .cloned()
        .unwrap_or_else(|| v1::RecoveryBatch {
            recovery_id: recovery_id.to_owned(),
            created_at: Some(ts(tx.now)),
            ..Default::default()
        });
    batch.revision += 1;
    batch.total_leads = total;
    batch.unresolved_count = unresolved;
    tx.put(batch);
}

/// Retry budget exhausted: checkpoint-stop the leads as recovery-paused and publish their batch.
pub(crate) fn recovery_pause(
    tx: &mut Tx,
    recovery_id: &str,
    lead_ids: &[String],
) -> Result<v1::RecoveryBatch, crate::error::Rejection> {
    if lead_ids.is_empty() {
        return Err(invalid());
    }
    for lead_id in lead_ids {
        if tx.get::<v1::Agent>(lead_id).is_none() {
            return Err(not_found());
        }
        set_agent_state(tx, lead_id, AgentState::Stopped);
        if let Some(meta) = tx.internal().agents.get_mut(lead_id) {
            meta.recovery_paused = true;
        }
        tx.put(v1::RecoveryLeadEntry {
            recovery_id: recovery_id.to_owned(),
            lead_id: lead_id.clone(),
            unresolved: true,
            last_outcome: None,
        });
        touch_batch(tx, recovery_id);
        if let Some(mission_id) = mission_of_agent(tx.state(), lead_id) {
            refresh_mission(tx, &mission_id);
        }
    }
    tx.get::<v1::RecoveryBatch>(recovery_id)
        .cloned()
        .ok_or_else(not_found)
}

fn outcome(
    lead_id: &str,
    status: RecoveryOutcomeStatus,
    class: Option<ErrorClass>,
    detail: &str,
) -> v1::RecoveryLeadOutcome {
    v1::RecoveryLeadOutcome {
        lead_id: lead_id.to_owned(),
        status: Some(status as i32),
        error_class: class.map(|c| c as i32),
        detail: detail.chars().take(256).collect(),
    }
}

fn decide_lead(tx: &mut Tx, recovery_id: &str, lead_id: &str) -> v1::RecoveryLeadOutcome {
    use RecoveryOutcomeStatus as S;
    let key = format!("{recovery_id}/{lead_id}");
    let Some(entry) = tx.get::<v1::RecoveryLeadEntry>(&key).cloned() else {
        return outcome(
            lead_id,
            S::RecoveryOutcomeSkipped,
            None,
            "not a member of this recovery batch",
        );
    };
    if !entry.unresolved {
        return outcome(lead_id, S::RecoveryOutcomeSkipped, None, "already resumed");
    }
    let Some(agent) = tx.get::<v1::Agent>(lead_id).cloned() else {
        return outcome(lead_id, S::RecoveryOutcomeSkipped, None, "superseded");
    };
    let meta = tx
        .internal_ref()
        .agents
        .get(lead_id)
        .cloned()
        .unwrap_or_default();
    let result = if meta.explicit_stop
        || !meta.recovery_paused
        || agent_state(&agent) != Some(AgentState::Stopped)
    {
        if meta.explicit_stop {
            outcome(
                lead_id,
                S::RecoveryOutcomeStillPaused,
                None,
                "explicit stop requires its own resume",
            )
        } else {
            outcome(
                lead_id,
                S::RecoveryOutcomeSkipped,
                None,
                "no longer recovery-paused",
            )
        }
    } else if tx
        .get::<v1::Mission>(&meta.mission_id)
        .is_some_and(|mission| pause_phase(mission) != v1::PausePhase::Live)
    {
        outcome(
            lead_id,
            S::RecoveryOutcomeStillPaused,
            None,
            "Pause Tree is in effect",
        )
    } else {
        let blocked = tx.get::<v1::Pin>(lead_id).and_then(|pin| {
            let account = tx.get::<v1::Account>(&pin.account_key)?;
            match (account_status(account), account_health(account)) {
                (Some(Status::AccountStatusCooldown), _) => Some(ErrorClass::MacroQuotaExhausted),
                (_, Some(AccountHealth::Unhealthy)) => Some(ErrorClass::ProviderOutage),
                _ => None,
            }
        });
        match blocked {
            Some(class) => outcome(
                lead_id,
                S::RecoveryOutcomeFailedRetryable,
                Some(class),
                "pinned account is not healthy yet",
            ),
            None => {
                set_agent_state(tx, lead_id, AgentState::Running);
                continue_turn(tx, lead_id);
                if let Some(meta) = tx.internal().agents.get_mut(lead_id) {
                    meta.recovery_paused = false;
                }
                tx.enqueue(
                    format!("resume:{recovery_id}:{lead_id}"),
                    "resume",
                    ("agents", lead_id),
                    Vec::new(),
                );
                if !meta.mission_id.is_empty() {
                    refresh_mission(tx, &meta.mission_id);
                }
                outcome(
                    lead_id,
                    S::RecoveryOutcomeResumed,
                    None,
                    "continuation committed",
                )
            }
        }
    };
    let resumed = result.status == Some(S::RecoveryOutcomeResumed as i32);
    tx.put(v1::RecoveryLeadEntry {
        recovery_id: recovery_id.to_owned(),
        lead_id: lead_id.to_owned(),
        unresolved: entry.unresolved && !resumed,
        last_outcome: Some(result.clone()),
    });
    touch_batch(tx, recovery_id);
    result
}

/// Durable `ResumeAll`: one attempt per `(recovery_id, idempotency_key)`; identical retries read the
/// saved outcomes without dispatch, a changed selection under the same key conflicts.
pub(crate) fn resume_all(
    tx: &mut Tx,
    actor: &str,
    request: &v1::ResumeAllRequest,
) -> Result<Vec<v1::RecoveryLeadOutcome>, crate::error::Rejection> {
    akort_proto::parse_request_id("idempotency_key", &request.idempotency_key)
        .map_err(|_| invalid())?;
    if request.lead_ids.is_empty() || request.lead_ids.len() > MAX_RESUME_SELECTION {
        return Err(invalid());
    }
    let mut seen = std::collections::BTreeSet::new();
    if !request
        .lead_ids
        .iter()
        .all(|id| !id.is_empty() && seen.insert(id.as_str()))
    {
        return Err(invalid());
    }
    let selection = serde_json::to_string(&request.lead_ids).map_err(|_| invalid())?;
    let digest = digest_hex(&[selection.as_bytes()]);
    let saved: Option<(String, String)> = tx
        .sql
        .query_row(
            "SELECT actor, selection_digest FROM recovery_attempts WHERE recovery_id = ?1 AND idempotency_key = ?2",
            params![request.recovery_id, request.idempotency_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| issue(IssueCode::Unsupported))?;
    if let Some((saved_actor, saved_digest)) = saved {
        if saved_actor != actor || saved_digest != digest {
            return Err(issue(IssueCode::IdempotencyConflict));
        }
        return load_outcomes(tx.sql, &request.recovery_id, &request.idempotency_key)
            .map_err(|_| issue(IssueCode::Unsupported));
    }
    if tx.get::<v1::RecoveryBatch>(&request.recovery_id).is_none() {
        return Err(not_found());
    }
    let mut outcomes = Vec::with_capacity(request.lead_ids.len());
    for lead_id in &request.lead_ids {
        outcomes.push(decide_lead(tx, &request.recovery_id, lead_id));
    }
    let remaining = tx
        .get::<v1::RecoveryBatch>(&request.recovery_id)
        .map(|batch| batch.unresolved_count)
        .unwrap_or_default();
    let cursor = tx.next_cursor as i64;
    let store = || -> Result<(), rusqlite::Error> {
        tx.sql.execute(
            "INSERT INTO recovery_attempts (recovery_id, idempotency_key, actor, selection_digest, selection, remaining_unresolved, outcome_count, committed_cursor)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                request.recovery_id,
                request.idempotency_key,
                actor,
                digest,
                selection,
                remaining as i64,
                outcomes.len() as i64,
                cursor
            ],
        )?;
        for (ordinal, outcome) in outcomes.iter().enumerate() {
            tx.sql.execute(
                "INSERT INTO recovery_outcomes (recovery_id, idempotency_key, ordinal, lead_id, body) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    request.recovery_id,
                    request.idempotency_key,
                    ordinal as i64,
                    outcome.lead_id,
                    prost::Message::encode_to_vec(outcome)
                ],
            )?;
        }
        Ok(())
    };
    store().map_err(|_| issue(IssueCode::Unsupported))?;
    Ok(outcomes)
}

pub(crate) fn load_outcomes(
    conn: &rusqlite::Connection,
    recovery_id: &str,
    key: &str,
) -> Result<Vec<v1::RecoveryLeadOutcome>, crate::error::DaemonError> {
    let mut stmt = conn.prepare(
        "SELECT body FROM recovery_outcomes WHERE recovery_id = ?1 AND idempotency_key = ?2 ORDER BY ordinal",
    )?;
    let mut rows = stmt.query(params![recovery_id, key])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let body: Vec<u8> = row.get(0)?;
        out.push(<v1::RecoveryLeadOutcome as prost::Message>::decode(
            body.as_slice(),
        )?);
    }
    Ok(out)
}

pub(crate) fn load_attempt_remaining(
    conn: &rusqlite::Connection,
    recovery_id: &str,
    key: &str,
) -> Result<Option<u64>, crate::error::DaemonError> {
    let remaining: Option<i64> = conn
        .query_row(
            "SELECT remaining_unresolved FROM recovery_attempts WHERE recovery_id = ?1 AND idempotency_key = ?2",
            params![recovery_id, key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(remaining.map(|r| r as u64))
}
