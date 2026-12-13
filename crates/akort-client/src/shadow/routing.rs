use prost::Message;

use super::world::{FallbackState, World, bump, ref_id, ts};
use super::{Committed, Outcome, Rejection, Shared, check_revision, issue, revision_conflict};
use crate::v1::event::Change;
use crate::{ClientError, staging, v1};

type R<T> = Result<T, ClientError>;

use v1::AccountLifecycleStatus as Status;

fn status_of(account: &v1::Account) -> Option<Status> {
    account.status.and_then(|s| Status::try_from(s).ok())
}

fn mode_of(route: &v1::RouteTarget) -> Option<v1::RouteExecutionMode> {
    route
        .execution_mode
        .and_then(|m| v1::RouteExecutionMode::try_from(m).ok())
}

/// Why a pin moves; drives Tier 1 versus Tier 2 eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoveCause {
    MacroQuota,
    SustainedOutage,
    ModelError,
    ForcedDrain,
}

impl MoveCause {
    fn error_class(self) -> Option<v1::ErrorClass> {
        match self {
            Self::MacroQuota => Some(v1::ErrorClass::MacroQuotaExhausted),
            Self::SustainedOutage => Some(v1::ErrorClass::ProviderOutage),
            Self::ModelError => Some(v1::ErrorClass::FatalConfig),
            Self::ForcedDrain => None,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::MacroQuota => "macro_quota",
            Self::SustainedOutage => "sustained_outage",
            Self::ModelError => "model_error",
            Self::ForcedDrain => "forced_drain",
        }
    }
}

impl World {
    fn account_eligible(&self, key: &str) -> bool {
        self.accounts.get(key).is_some_and(|a| {
            status_of(&a.account) == Some(Status::AccountStatusActive)
                && a.account.health == Some(v1::AccountHealth::Healthy as i32)
                && a.outage_since.is_none()
                && !a.fatal
        })
    }

    fn quota_used(&self, key: &str) -> f64 {
        self.quotas
            .values()
            .filter(|q| q.account_key == key)
            .map(|q| q.used_fraction)
            .fold(0.0, f64::max)
    }

    /// The healthiest ACTIVE account in a pool, by lowest quota use then key.
    pub(crate) fn best_account(&self, pool: &str, exclude: &[&str]) -> Option<String> {
        let mut candidates: Vec<&String> = self
            .accounts
            .iter()
            .filter(|(key, rec)| rec.pool_key == pool && !exclude.contains(&key.as_str()))
            .filter(|(key, _)| self.account_eligible(key))
            .map(|(key, _)| key)
            .collect();
        candidates.sort_by(|a, b| {
            self.quota_used(a)
                .total_cmp(&self.quota_used(b))
                .then_with(|| a.cmp(b))
        });
        candidates.first().map(|k| (*k).clone())
    }

    /// Resolves the effective policy: mission override, then role, then harness pool.
    pub(crate) fn policy_for(&self, agent_id: &str) -> Option<String> {
        use v1::fallback_policy::Scope;
        let rec = self.agents.get(agent_id)?;
        let pool = self
            .pins
            .get(agent_id)
            .and_then(|p| p.route.as_ref())
            .map(|r| r.pool_key.clone());
        let find = |pred: &dyn Fn(&Scope) -> bool| {
            self.policies
                .iter()
                .find(|(_, p)| p.scope.as_ref().is_some_and(pred))
                .map(|(id, _)| id.clone())
        };
        find(&|s| matches!(s, Scope::MissionId(m) if *m == rec.mission_id))
            .or_else(|| find(&|s| matches!(s, Scope::RoleKey(r) if *r == rec.agent.role_key)))
            .or_else(|| find(&|s| matches!(s, Scope::PoolKey(p) if Some(p) == pool.as_ref())))
    }

    pub(crate) fn policy_by_role(&self, role: &str) -> Option<String> {
        use v1::fallback_policy::Scope;
        self.policies
            .iter()
            .find(|(_, p)| matches!(&p.scope, Some(Scope::RoleKey(r)) if r == role))
            .map(|(id, _)| id.clone())
    }

    fn chain_entries(&self, policy_id: &str) -> Vec<v1::FallbackEntry> {
        let Some(chain) = self.policies.get(policy_id).and_then(|p| p.chain.as_ref()) else {
            return Vec::new();
        };
        let chain_id = ref_id(&chain.r#ref).to_owned();
        self.fallback_entries
            .iter()
            .filter(|((c, _), _)| *c == chain_id)
            .map(|(_, e)| e.clone())
            .collect()
    }

    pub(crate) fn effective_trigger(
        &self,
        policy_id: &str,
        entry_index: Option<u64>,
    ) -> v1::FallbackTrigger {
        let policy = self.policies.get(policy_id);
        let base = policy.and_then(|p| p.trigger).unwrap_or_default();
        entry_index
            .and_then(|index| {
                self.chain_entries(policy_id)
                    .into_iter()
                    .find(|e| e.ordinal == index)
            })
            .and_then(|e| e.trigger_override)
            .unwrap_or(base)
    }

    /// Validates the origin-host invariant: local routes run on the agent's host, remote routes only infer elsewhere.
    fn route_usable(&self, agent_id: &str, route: &v1::RouteTarget) -> bool {
        let Some(origin) = self
            .agents
            .get(agent_id)
            .map(|a| a.agent.execution_environment_id.clone())
        else {
            return false;
        };
        match mode_of(route) {
            Some(v1::RouteExecutionMode::LocalExecution) => route.environment_id == origin,
            Some(v1::RouteExecutionMode::RemoteInferenceLocalExecution) => {
                route.environment_id != origin
                    && self
                        .capacities
                        .get(&(route.environment_id.clone(), "gpu".to_owned()))
                        .copied()
                        .unwrap_or(0)
                        > self
                            .leases
                            .values()
                            .filter(|l| {
                                l.environment_id == route.environment_id && l.resource_key == "gpu"
                            })
                            .map(|l| l.slots)
                            .sum::<u32>()
            }
            None => false,
        }
    }

    /// Replaces an agent's pin with a new generation; reserves or releases the remote inference slot.
    pub(crate) fn repin(
        &mut self,
        agent_id: &str,
        route: v1::RouteTarget,
        account: &str,
        kind: v1::RouteEventKind,
        cause: Option<v1::ErrorClass>,
        reason: &str,
    ) -> Option<v1::Pin> {
        let old = self.pins.get(agent_id).cloned();
        let lease =
            if mode_of(&route) == Some(v1::RouteExecutionMode::RemoteInferenceLocalExecution) {
                Some(self.try_acquire(&route.environment_id, "gpu", agent_id, 1)?)
            } else {
                None
            };
        if let Some(old_lease) = old.as_ref().and_then(|p| p.inference_slot_lease_id.clone()) {
            self.release_lease_now(&old_lease);
        }
        let generation = old.as_ref().map_or(0, |p| p.generation) + 1;
        let id = format!("pin-{agent_id}");
        let pin = v1::Pin {
            r#ref: Some(self.r("pin", &id, generation)),
            agent_id: agent_id.to_owned(),
            route: Some(route.clone()),
            account_key: account.to_owned(),
            generation,
            checkpoint_ref: Some(self.r("checkpoint", &format!("ckpt-{agent_id}-{generation}"), 1)),
            inference_slot_lease_id: lease,
        };
        self.pins.insert(agent_id.to_owned(), pin.clone());
        let event_id = self.next_id("route-event");
        let event = v1::RouteEvent {
            r#ref: Some(self.r("route_event", &event_id, 1)),
            agent_id: agent_id.to_owned(),
            pin_generation: generation,
            kind: Some(kind as i32),
            from_route: old.as_ref().and_then(|p| p.route.clone()),
            to_route: Some(route),
            from_account_key: old
                .as_ref()
                .map(|p| p.account_key.clone())
                .unwrap_or_default(),
            to_account_key: account.to_owned(),
            cause: cause.map(|c| c as i32),
            reason_code: reason.to_owned(),
            occurred_at: ts(self.now),
        };
        self.route_history.insert(event_id, event.clone());
        self.emit(Change::Pin(pin.clone()));
        self.emit(Change::RouteEvent(event));
        let pin_ref = pin.r#ref.clone();
        self.update_agent(agent_id, |rec| {
            rec.agent.pin_ref = pin_ref;
            rec.agent.overlay = None;
        });
        if let Some(old) = old {
            self.settle_account(&old.account_key);
        }
        Some(pin)
    }

    pub(crate) fn release_pin(&mut self, agent_id: &str, kind: v1::RouteEventKind, reason: &str) {
        let Some(pin) = self.pins.remove(agent_id) else {
            return;
        };
        if let Some(lease) = pin.inference_slot_lease_id.clone() {
            self.release_lease_now(&lease);
        }
        let event_id = self.next_id("route-event");
        let event = v1::RouteEvent {
            r#ref: Some(self.r("route_event", &event_id, 1)),
            agent_id: agent_id.to_owned(),
            pin_generation: pin.generation,
            kind: Some(kind as i32),
            from_route: pin.route.clone(),
            to_route: None,
            from_account_key: pin.account_key.clone(),
            to_account_key: String::new(),
            cause: None,
            reason_code: reason.to_owned(),
            occurred_at: ts(self.now),
        };
        self.route_history.insert(event_id, event.clone());
        let deleted = self.r("pin", ref_id(&pin.r#ref), pin.generation + 1);
        self.emit(Change::Deleted(deleted));
        self.emit(Change::RouteEvent(event));
        self.fallback.remove(agent_id);
        self.settle_account(&pin.account_key);
    }

    fn pin_count(&self, account: &str) -> usize {
        self.pins
            .values()
            .filter(|p| p.account_key == account)
            .count()
    }

    /// Applies a pending lifecycle destination once a draining account has no pins left.
    pub(crate) fn settle_account(&mut self, account: &str) {
        if self.pin_count(account) > 0 {
            return;
        }
        let Some(rec) = self.accounts.get_mut(account) else {
            return;
        };
        let Some(pending) = rec.account.pending_status.take() else {
            return;
        };
        rec.account.status = Some(pending);
        bump(&mut rec.account.r#ref);
        let account = rec.account.clone();
        self.emit(Change::Account(account));
    }

    /// Tier 1 (same pool, sticky until exhaustion or sustained outage) then Tier 2 (ordered chain). Returns whether the pin moved.
    pub(crate) fn fall_back(&mut self, agent_id: &str, cause: MoveCause) -> bool {
        let Some(pin) = self.pins.get(agent_id).cloned() else {
            return false;
        };
        let route = pin.route.clone().unwrap_or_default();
        let policy = self.policy_for(agent_id);
        let state = self.fallback.get(agent_id).cloned();
        if cause != MoveCause::ModelError
            && let Some(account) = self.best_account(&route.pool_key, &[pin.account_key.as_str()])
        {
            self.remember_primary(agent_id, policy.as_deref(), &pin, state.as_ref());
            return self
                .repin(
                    agent_id,
                    route,
                    &account,
                    v1::RouteEventKind::Rollover,
                    cause.error_class(),
                    cause.reason(),
                )
                .is_some();
        }
        let Some(policy) = policy else {
            return false;
        };
        let trigger = self.effective_trigger(&policy, state.as_ref().and_then(|s| s.chain_index));
        let allowed = match cause {
            MoveCause::MacroQuota => trigger.on_macro_quota,
            MoveCause::SustainedOutage => trigger.on_provider_outage_after_secs.is_some(),
            MoveCause::ModelError => trigger.on_model_error,
            MoveCause::ForcedDrain => true,
        };
        if !allowed {
            return false;
        }
        let start = state
            .as_ref()
            .and_then(|s| s.chain_index)
            .map_or(0, |i| i + 1);
        let entries = self.chain_entries(&policy);
        for entry in entries.into_iter().filter(|e| e.ordinal >= start) {
            let Some(target) = entry.route.clone() else {
                continue;
            };
            if !self.route_usable(agent_id, &target) {
                continue;
            }
            let Some(account) = self.best_account(&target.pool_key, &[pin.account_key.as_str()])
            else {
                continue;
            };
            self.remember_primary(agent_id, Some(&policy), &pin, state.as_ref());
            if self
                .repin(
                    agent_id,
                    target,
                    &account,
                    v1::RouteEventKind::Rollover,
                    cause.error_class(),
                    cause.reason(),
                )
                .is_some()
            {
                if let Some(s) = self.fallback.get_mut(agent_id) {
                    s.chain_index = Some(entry.ordinal);
                    s.failback_pending = false;
                }
                return true;
            }
        }
        false
    }

    fn remember_primary(
        &mut self,
        agent_id: &str,
        policy: Option<&str>,
        pin: &v1::Pin,
        state: Option<&FallbackState>,
    ) {
        if state.is_some() {
            return;
        }
        self.fallback.insert(
            agent_id.to_owned(),
            FallbackState {
                policy_id: policy.unwrap_or_default().to_owned(),
                primary_route: pin.route.clone().unwrap_or_default(),
                primary_account: pin.account_key.clone(),
                chain_index: None,
                failback_pending: false,
            },
        );
    }

    /// Returns a fallen-back agent to its primary route; execution authority never moves.
    pub(crate) fn fail_back(&mut self, agent_id: &str) -> Option<v1::Pin> {
        let state = self.fallback.get(agent_id).cloned()?;
        if !self.account_eligible(&state.primary_account) {
            return None;
        }
        let pin = self.repin(
            agent_id,
            state.primary_route.clone(),
            &state.primary_account,
            v1::RouteEventKind::Failback,
            None,
            "failback",
        )?;
        self.fallback.remove(agent_id);
        Some(pin)
    }

    /// The primary's green edge: apply each fallen-back agent's failback policy.
    pub(crate) fn primary_green(&mut self, account: &str) {
        let agents: Vec<(String, String)> = self
            .fallback
            .iter()
            .filter(|(_, s)| s.primary_account == account)
            .map(|(id, s)| (id.clone(), s.policy_id.clone()))
            .collect();
        for (agent, policy) in agents {
            let mode = self
                .policies
                .get(&policy)
                .and_then(|p| p.failback)
                .and_then(|f| v1::FailbackPolicy::try_from(f).ok())
                .unwrap_or(v1::FailbackPolicy::FailbackNewAgentsImmediately);
            if mode == v1::FailbackPolicy::FailbackNextTurn
                && let Some(s) = self.fallback.get_mut(&agent)
            {
                s.failback_pending = true;
            }
        }
    }

    fn spawn_route(
        &self,
        role: &str,
        route_ref: &Option<v1::Ref>,
    ) -> Result<(v1::RouteTarget, String), Rejection> {
        let policy = self
            .policy_by_role(role)
            .and_then(|id| self.policies.get(&id).cloned());
        let primary = policy.as_ref().and_then(|p| p.primary.clone());
        match route_ref {
            Some(r) if r.kind == "account" => {
                let rec = self
                    .accounts
                    .get(&r.id)
                    .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
                if rec.fatal {
                    return Err(fatal_route(self, &r.id));
                }
                if !self.account_eligible(&r.id) {
                    return Err(gate(self, "account_not_admitting", &r.id));
                }
                let route = primary
                    .filter(|p| p.pool_key == rec.pool_key)
                    .or_else(|| self.default_route(&rec.pool_key))
                    .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
                Ok((route, r.id.clone()))
            }
            Some(r) if r.kind == "pool" => {
                let account = self
                    .best_account(&r.id, &[])
                    .ok_or_else(|| gate(self, "pool_exhausted", &r.id))?;
                let route = self
                    .default_route(&r.id)
                    .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
                Ok((route, account))
            }
            _ => {
                let route = primary.ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
                let account = self
                    .best_account(&route.pool_key, &[])
                    .ok_or_else(|| gate(self, "pool_exhausted", &route.pool_key))?;
                Ok((route, account))
            }
        }
    }

    fn default_route(&self, pool: &str) -> Option<v1::RouteTarget> {
        let harness = self.pools.get(pool)?.harness_key.clone();
        let model = self.models.values().find(|m| m.harness_key == harness)?;
        let local = model.host_environment_id == self.env_id;
        Some(v1::RouteTarget {
            environment_id: model.host_environment_id.clone(),
            harness_key: harness,
            model_key: model.model_key.clone(),
            pool_key: pool.to_owned(),
            effort_key: None,
            execution_mode: Some(if local {
                v1::RouteExecutionMode::LocalExecution
            } else {
                v1::RouteExecutionMode::RemoteInferenceLocalExecution
            } as i32),
        })
    }
}

fn gate(world: &World, kind: &str, id: &str) -> Rejection {
    Box::new(v1::Issue {
        code: Some(v1::IssueCode::GateBlocked as i32),
        blockers: Some(world.r(kind, id, 0)),
        blocker_count: Some(1),
        ..Default::default()
    })
}

/// The only class that may surface as "not accepted".
fn fatal_route(world: &World, account: &str) -> Rejection {
    Box::new(v1::Issue {
        code: Some(v1::IssueCode::ProviderFailure as i32),
        provider: Some(v1::ProviderError {
            class: Some(v1::ErrorClass::FatalConfig as i32),
            retry_after_ms: None,
            resets_at: None,
            route_ref: Some(world.r("account", account, 0)),
            diagnostic_ref: None,
            reason_code: "invalid_credentials".to_owned(),
        }),
        ..Default::default()
    })
}

fn validate_route(route: &v1::RouteTarget, origin: &str) -> Result<(), Rejection> {
    match mode_of(route) {
        Some(v1::RouteExecutionMode::LocalExecution) if route.environment_id == origin => Ok(()),
        Some(v1::RouteExecutionMode::RemoteInferenceLocalExecution)
            if route.environment_id != origin =>
        {
            Ok(())
        }
        _ => Err(issue(v1::IssueCode::InvalidArgument)),
    }
}

impl Shared {
    pub(crate) fn spawn(&self, req: v1::SpawnRequest) -> R<v1::Receipt> {
        self.command("spawn", &req, req.meta.as_ref(), |w, _| {
            let parent = w
                .agents
                .get(&req.parent_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if req.role_key.is_empty() {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let (route, account) = w.spawn_route(&req.role_key, &req.route_ref)?;
            validate_route(&route, &parent.agent.execution_environment_id)?;
            let id = w.next_id("agent");
            let ordinal = w.seq;
            let agent = v1::Agent {
                r#ref: Some(w.r("agent", &id, 0)),
                parent_id: Some(req.parent_id.clone()),
                thread_id: format!("thread-{id}"),
                title: format!("{} {}", req.role_key, ordinal),
                role_key: req.role_key.clone(),
                state: Some(v1::AgentState::Running as i32),
                overlay: None,
                pin_ref: None,
                stage_ref: req.stages_ref.clone(),
                child_count: 0,
                wave_id: req.wave_id.clone(),
                execution_environment_id: parent.agent.execution_environment_id.clone(),
            };
            w.agents.insert(
                id.clone(),
                super::world::AgentRec {
                    agent,
                    mission_id: parent.mission_id.clone(),
                    depth: parent.depth + 1,
                    ordinal,
                    current_turn: format!("turn-{id}-01"),
                    recovery_paused: false,
                },
            );
            w.update_agent(&req.parent_id, |rec| rec.agent.child_count += 1);
            w.repin(
                &id,
                route,
                &account,
                v1::RouteEventKind::Pinned,
                None,
                "spawn",
            )
            .ok_or_else(|| gate(w, "inference_slots_full", &id))?;
            Ok(Committed::completed(
                w.agents[&id].agent.r#ref.clone().unwrap_or_default(),
            ))
        })
    }

    /// Stores a policy and its ordered chain; every route must carry an execution mode consistent with its host.
    pub(crate) fn set_fallback_policy(&self, req: v1::SetFallbackPolicyRequest) -> R<v1::Receipt> {
        self.command("set_fallback_policy", &req, req.meta.as_ref(), |w, ctx| {
            let mut policy = req
                .policy
                .clone()
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            if policy.scope.is_none() {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            if let Some(f) = policy.failback {
                v1::FailbackPolicy::try_from(f)
                    .map_err(|_| issue(v1::IssueCode::InvalidArgument))?;
            } else {
                policy.failback = Some(v1::FailbackPolicy::FailbackNewAgentsImmediately as i32);
            }
            let origin = ctx.target.environment_id.clone();
            let primary = policy
                .primary
                .clone()
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            validate_route(&primary, &origin)?;
            let entries = match &req.entries_ref {
                Some(_) => {
                    let body = w.body_of_scoped(
                        &req.entries_ref,
                        v1::StagePurpose::FallbackChain,
                        &ctx.target,
                    )?;
                    staging::decode_rows::<v1::FallbackEntry>(&body)
                        .map_err(|_| issue(v1::IssueCode::InvalidArgument))?
                }
                None => Vec::new(),
            };
            for entry in &entries {
                validate_route(
                    entry
                        .route
                        .as_ref()
                        .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?,
                    &origin,
                )?;
            }
            let id = policy
                .r#ref
                .as_ref()
                .map(|r| r.id.clone())
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| w.next_id("policy"));
            let current = w
                .policies
                .get(&id)
                .map_or(0, |p| p.r#ref.as_ref().map_or(0, |r| r.revision));
            check_revision(ctx.expected_revision, current)?;
            let chain_id = format!("chain-{id}");
            w.fallback_entries
                .retain(|(chain, _), _| *chain != chain_id);
            for (ordinal, mut entry) in entries.into_iter().enumerate() {
                let entry_id = format!("{chain_id}-{ordinal:03}");
                entry.r#ref = Some(w.r("fallback_entry", &entry_id, current + 1));
                entry.ordinal = ordinal as u64;
                w.fallback_entries
                    .insert((chain_id.clone(), ordinal as u64), entry);
            }
            let count = w
                .fallback_entries
                .keys()
                .filter(|(c, _)| *c == chain_id)
                .count() as u64;
            policy.r#ref = Some(w.r("policy", &id, current + 1));
            policy.chain = Some(v1::FallbackChain {
                r#ref: Some(w.r("fallback_chain", &chain_id, current + 1)),
                entry_count: count,
            });
            let r = policy.r#ref.clone().unwrap_or_default();
            w.policies.insert(id, policy);
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    /// Explicit failback for the pin generation the caller saw.
    pub(crate) fn failback(&self, req: v1::FailbackRequest) -> R<v1::Receipt> {
        self.command("failback", &req, req.meta.as_ref(), |w, ctx| {
            let agent = ctx.target.entity_id.clone().unwrap_or_default();
            let pin = w
                .pins
                .get(&agent)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if pin.generation != req.pin_generation {
                return Err(revision_conflict(pin.generation));
            }
            if !w.fallback.contains_key(&agent) {
                return Err(gate(w, "not_fallen_back", &agent));
            }
            let pin = w
                .fail_back(&agent)
                .ok_or_else(|| gate(w, "primary_unavailable", &agent))?;
            Ok(Committed::completed(pin.r#ref.unwrap_or_default()))
        })
    }

    pub(crate) fn register_harness(&self, req: v1::RegisterHarnessRequest) -> R<v1::Receipt> {
        self.command("register_harness", &req, req.meta.as_ref(), |w, ctx| {
            let body = w.body_of_scoped(&req.config_ref, v1::StagePurpose::Config, &ctx.target)?;
            let mut harness = v1::Harness::decode(body.as_slice())
                .map_err(|_| issue(v1::IssueCode::InvalidArgument))?;
            if harness.harness_key.is_empty()
                || harness.label.is_empty()
                || w.harnesses.contains_key(&harness.harness_key)
            {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let key = harness.harness_key.clone();
            harness.r#ref = Some(w.r("harness", &key, 1));
            harness.connection = Some(v1::HarnessConnection::Available as i32);
            harness.handshake_verified = false;
            harness.permission_reviewed = false;
            for column in super::atlas::CAPABILITY_COLUMNS {
                w.capabilities.insert(
                    (key.clone(), column.to_owned()),
                    v1::Capability {
                        key: column.to_owned(),
                        support: Some(v1::CapabilitySupport::Unknown as i32),
                        reason: "handshake pending".to_owned(),
                        effective_at: ts(w.now),
                        revision: 1,
                    },
                );
            }
            w.labels
                .insert(format!("harness:{key}"), harness.label.clone());
            let r = harness.r#ref.clone().unwrap_or_default();
            w.harnesses.insert(key, harness);
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn set_mcp_server(&self, req: v1::SetMcpServerRequest) -> R<v1::Receipt> {
        use v1::McpServerAction as A;
        self.command("set_mcp_server", &req, req.meta.as_ref(), |w, _| {
            let action = req
                .action
                .and_then(|a| A::try_from(a).ok())
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            let key = ref_id(&req.config_ref).to_owned();
            if action == A::Add || action == A::Update {
                return Err(issue(v1::IssueCode::Unsupported));
            }
            if action == A::Remove {
                w.mcp_servers
                    .remove(&key)
                    .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
                let r = w.r("mcp_server", &key, 0);
                w.emit(Change::Deleted(r.clone()));
                return Ok(Committed::completed(r));
            }
            let server = w
                .mcp_servers
                .get_mut(&key)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            server.state = Some(if action == A::Enable {
                v1::McpServerState::Enabled
            } else {
                v1::McpServerState::Disabled
            } as i32);
            bump(&mut server.r#ref);
            let r = server.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    /// DRAINING keeps pins; a KEEP_PINS disconnect waits in DRAINING until zero pins, FORCE_MIGRATE reconciles each pin.
    pub(crate) fn set_account_status(&self, req: v1::SetAccountStatusRequest) -> R<v1::Receipt> {
        let key = req.idempotency_key.clone();
        self.keyed("set_account_status", &req, &key, |w, _| set_status(w, &req))
    }
}

fn set_status(w: &mut World, req: &v1::SetAccountStatusRequest) -> Outcome {
    let status = req
        .status
        .and_then(|s| Status::try_from(s).ok())
        .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
    let drain = req
        .drain_policy
        .and_then(|d| v1::AccountDrainPolicy::try_from(d).ok())
        .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
    let rec = w
        .accounts
        .get(&req.account_id)
        .cloned()
        .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
    if rec.account.harness_key != req.harness_id {
        return Err(issue(v1::IssueCode::NotFound));
    }
    let current = status_of(&rec.account);
    match status {
        Status::AccountStatusCooldown => return Err(issue(v1::IssueCode::Unsupported)),
        Status::AccountStatusActive => {
            if current == Some(Status::AccountStatusDisconnected) {
                return Err(gate(w, "reconnect_required", &req.account_id));
            }
            let resets = rec
                .account
                .resets_at
                .as_ref()
                .map(|t| t.seconds)
                .unwrap_or(0);
            if current == Some(Status::AccountStatusCooldown) && w.now.timestamp() < resets {
                return Err(gate(w, "cooldown", &req.account_id));
            }
        }
        Status::AccountStatusDraining
        | Status::AccountStatusDisabled
        | Status::AccountStatusDisconnected => {}
    }
    let terminal = matches!(
        status,
        Status::AccountStatusDisabled | Status::AccountStatusDisconnected
    );
    if terminal && drain == v1::AccountDrainPolicy::AccountDrainForceMigratePins {
        let mut pinned: Vec<String> = w
            .pins
            .values()
            .filter(|p| p.account_key == req.account_id)
            .map(|p| p.agent_id.clone())
            .collect();
        pinned.sort();
        for agent in pinned {
            if !w.fall_back(&agent, MoveCause::ForcedDrain) {
                w.stop_agent_now(&agent);
            }
        }
    }
    let pins = w
        .pins
        .values()
        .filter(|p| p.account_key == req.account_id)
        .count();
    let rec = w
        .accounts
        .get_mut(&req.account_id)
        .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
    let pending = terminal && pins > 0;
    if pending {
        rec.account.status = Some(Status::AccountStatusDraining as i32);
        rec.account.pending_status = Some(status as i32);
    } else {
        rec.account.status = Some(status as i32);
        rec.account.pending_status = None;
        if status == Status::AccountStatusActive {
            rec.account.resets_at = None;
        }
    }
    bump(&mut rec.account.r#ref);
    let account = rec.account.clone();
    let r = account.r#ref.clone().unwrap_or_default();
    w.emit(Change::Account(account));
    Ok(if pending {
        Committed::accepted(r)
    } else {
        Committed::completed(r)
    })
}
