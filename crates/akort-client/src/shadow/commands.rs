use std::collections::BTreeSet;

use prost::Message;

use super::world::{
    CHECKPOINT_KIND, MissionCheckpoint, MissionRec, StagedBatch, TRANSFER_ACK_KIND, TransferAck,
    World, bump, ref_id, ref_rev, rref, target_key, ts,
};
use super::{Committed, Ctx, Rejection, Shared, check_revision, issue, revision_conflict};
use crate::v1::event::Change;
use crate::{ClientError, staging, v1};

type R<T> = Result<T, ClientError>;

const MAX_CHUNK: usize = 1024 * 1024;

fn enum_of<E: TryFrom<i32>>(value: Option<i32>) -> Result<E, Rejection> {
    value
        .and_then(|raw| E::try_from(raw).ok())
        .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))
}

fn state_of(agent: &v1::Agent) -> Option<v1::AgentState> {
    agent.state.and_then(|s| v1::AgentState::try_from(s).ok())
}

fn is_terminal(state: Option<v1::AgentState>) -> bool {
    matches!(
        state,
        Some(v1::AgentState::Done | v1::AgentState::Failed | v1::AgentState::Stopped)
    )
}

fn blocked(world: &World, kind: &str, id: &str, count: u64) -> Rejection {
    Box::new(v1::Issue {
        code: Some(v1::IssueCode::GateBlocked as i32),
        blockers: Some(world.r(kind, id, 0)),
        blocker_count: Some(count),
        ..Default::default()
    })
}

macro_rules! unsupported {
    ($($method:ident($req:ident)),* $(,)?) => {
        impl Shared {
            $(
                pub(crate) fn $method(&self, req: v1::$req) -> R<v1::Receipt> {
                    self.command(stringify!($method), &req, req.meta.as_ref(), |_, _| {
                        Err(issue(v1::IssueCode::Unsupported))
                    })
                }
            )*
        }
    };
}

unsupported!(
    create_project(CreateProjectRequest),
    preview_import(PreviewImportRequest),
    stage_import(StageImportRequest),
    commit_import(CommitImportRequest),
    cancel_import(CancelImportRequest),
    remove_import(RemoveImportRequest),
    create_mission(CreateMissionRequest),
    update_stage(UpdateStageRequest),
    ask_parent(AskParentRequest),
    escalate(EscalateRequest),
    set_permissions(SetPermissionsRequest),
    resume_agent(ResumeAgentRequest),
    restart_agent(RestartAgentRequest),
    review_delta(ReviewDeltaRequest),
    run_ready(RunReadyRequest),
    publish_contract(PublishContractRequest),
    link_pr(LinkPrRequest),
    unlink_pr(UnlinkPrRequest),
    generate_guide(GenerateGuideRequest),
    approve_pr(ApprovePrRequest),
    withdraw_merge(WithdrawMergeRequest),
    discover_models(DiscoverModelsRequest),
    connect_account(ConnectAccountRequest),
    update_role(UpdateRoleRequest),
    begin_pairing(BeginPairingRequest),
    pair_device(PairDeviceRequest),
    link_environment(LinkEnvironmentRequest),
    unlink_environment(UnlinkEnvironmentRequest),
    dispatch_branch(DispatchBranchRequest),
    deliver_peer_message(DeliverPeerMessageRequest),
    force_release(ForceReleaseRequest),
);

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|v| !v.is_empty())
}

impl World {
    pub(crate) fn agent_by_thread(&self, thread_id: &str) -> Option<String> {
        self.agents
            .values()
            .find(|a| a.agent.thread_id == thread_id)
            .map(|a| ref_id(&a.agent.r#ref).to_owned())
    }

    fn ctx_agent(&self, ctx: &Ctx) -> Result<String, Rejection> {
        let entity_id = non_empty(&ctx.target.entity_id);
        let thread_id = non_empty(&ctx.target.thread_id);
        let agent_id = match entity_id {
            Some(id) if self.agents.contains_key(id) => id.to_owned(),
            Some(_) => return Err(issue(v1::IssueCode::NotFound)),
            None => match thread_id {
                Some(t) => self
                    .agent_by_thread(t)
                    .ok_or_else(|| issue(v1::IssueCode::NotFound))?,
                None => return Err(issue(v1::IssueCode::InvalidArgument)),
            },
        };
        let rec = &self.agents[&agent_id];
        let mission_id = (!rec.mission_id.is_empty()).then_some(rec.mission_id.as_str());
        if thread_id.is_some_and(|t| t != rec.agent.thread_id)
            || non_empty(&ctx.target.mission_id).is_some_and(|mission| mission_id != Some(mission))
        {
            return Err(issue(v1::IssueCode::InvalidArgument));
        }
        Ok(agent_id)
    }

    fn agent_stored_target(&self, agent_id: &str) -> v1::Target {
        let rec = &self.agents[agent_id];
        v1::Target {
            environment_id: self.env_id.clone(),
            mission_id: (!rec.mission_id.is_empty()).then(|| rec.mission_id.clone()),
            thread_id: Some(rec.agent.thread_id.clone()),
            entity_id: Some(agent_id.to_owned()),
            ..Default::default()
        }
    }

    /// Resolves a message or staged batch, enforcing sealed status, purpose and target scope.
    pub(crate) fn body_of_scoped(
        &self,
        r: &Option<v1::Ref>,
        expected_purpose: v1::StagePurpose,
        consumer: &v1::Target,
    ) -> Result<Vec<u8>, Rejection> {
        let r = r
            .as_ref()
            .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
        if r.kind == "staged_batch" {
            if r.id.is_empty() {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            if !r.environment_id.is_empty() && r.environment_id != self.env_id {
                return Err(issue(v1::IssueCode::PermissionDenied));
            }
            let batch = self
                .staged
                .get(&r.id)
                .ok_or_else(|| issue(v1::IssueCode::PermissionDenied))?;
            let consumer_env = if consumer.environment_id.is_empty() {
                self.env_id.as_str()
            } else {
                consumer.environment_id.as_str()
            };
            let thread_entity_only_ok = consumer.thread_id.is_some()
                && consumer.entity_id.is_some()
                && batch.target_key
                    == target_key(&v1::Target {
                        environment_id: consumer.environment_id.clone(),
                        mission_id: None,
                        thread_id: consumer.thread_id.clone(),
                        entity_id: consumer.entity_id.clone(),
                        ..Default::default()
                    });
            let target_ok = batch.target_key.is_empty()
                || batch.target_key == target_key(consumer)
                || thread_entity_only_ok;
            if batch.environment_id != self.env_id || consumer_env != self.env_id || !target_ok {
                return Err(issue(v1::IssueCode::PermissionDenied));
            }
            if batch.sealed.is_none() {
                return Err(issue(v1::IssueCode::NotFound));
            }
            if batch.purpose != Some(expected_purpose as i32) {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
        }
        self.bodies
            .get(&r.id)
            .cloned()
            .ok_or_else(|| issue(v1::IssueCode::NotFound))
    }

    fn thread_queue(&self, thread_id: &str) -> Vec<v1::QueueItem> {
        let mut items: Vec<v1::QueueItem> = self
            .queue
            .values()
            .filter(|q| q.thread_id == thread_id)
            .cloned()
            .collect();
        items.sort_by(|a, b| a.order_key.cmp(&b.order_key));
        items
    }

    fn append_transcript(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        author: &str,
        text: String,
    ) -> v1::Ref {
        let ordinal = self
            .transcript
            .values()
            .filter(|i| i.thread_id == thread_id)
            .map(|i| i.ordinal)
            .max()
            .unwrap_or(0)
            + 1;
        let id = self.next_id("ti");
        let item = v1::TranscriptItem {
            r#ref: Some(self.r("transcript_item", &id, 1)),
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
            wave_id: String::new(),
            ordinal,
            occurred_at: ts(self.now),
            body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
                author_id: author.to_owned(),
                text,
                continuation_ref: None,
            })),
        };
        let r = item.r#ref.clone().unwrap_or_default();
        self.transcript.insert(id, item.clone());
        self.emit(Change::TranscriptItem(item));
        r
    }

    fn emit_queue(&mut self, id: &str) {
        if let Some(item) = self.queue.get_mut(id) {
            bump(&mut item.r#ref);
            let item = item.clone();
            self.emit(Change::QueueItem(item));
        }
    }

    fn delete_queue(&mut self, id: &str) {
        if let Some(item) = self.queue.remove(id) {
            let r = self.r("queue_item", id, ref_rev(&item.r#ref) + 1);
            self.emit(Change::Deleted(r));
        }
    }

    /// Blocks landing (`landing`) or MarkDone (`!landing`) on untriaged findings, prerequisites, checks and head.
    pub(crate) fn lane_blockers(&self, node_id: &str, landing: bool) -> Vec<v1::Blocker> {
        let mut out = Vec::new();
        let Some(rec) = self.nodes.get(node_id) else {
            return out;
        };
        let blocked = self.r("plan_node", node_id, rec.node.revision);
        let mut push = |reason: &str, blocking: v1::Ref| {
            out.push(v1::Blocker {
                r#ref: Some(self.r("blocker", &format!("{node_id}:{reason}:{}", blocking.id), 1)),
                blocked: Some(blocked.clone()),
                blocking: Some(blocking),
                reason_code: reason.to_owned(),
            });
        };
        for finding in self.findings.values().filter(|f| f.lane_id == node_id) {
            let resolved = finding.state == Some(v1::FindingState::Resolved as i32);
            if finding.disposition.is_none() && !resolved {
                let reason = if finding.kind.is_some() {
                    "untriaged_follow_up"
                } else {
                    "untriaged_finding"
                };
                push(reason, finding.r#ref.clone().unwrap_or_default());
            }
        }
        for edge in self.edges.values().filter(|e| e.dependent_id == node_id) {
            let satisfied = self
                .nodes
                .get(&edge.prerequisite_id)
                .is_none_or(|p| p.done || p.node.verdict == Some(v1::Verdict::Approve as i32));
            if !satisfied {
                push(
                    "prerequisite",
                    self.r("plan_node", &edge.prerequisite_id, 0),
                );
            }
        }
        if !landing {
            return out;
        }
        if rec.node.verdict != Some(v1::Verdict::Approve as i32) {
            push(
                "review_required",
                self.r("plan_node", node_id, rec.node.revision),
            );
        }
        if let Some(pr) = self.prs.values().find(|p| p.lane_id == node_id) {
            if rec.node.reviewed_sha.as_deref() != Some(pr.head_sha.as_str()) {
                push("stale_head", pr.r#ref.clone().unwrap_or_default());
            }
            for check in self
                .pr_checks
                .values()
                .filter(|c| c.pr_id == ref_id(&pr.r#ref) && c.head_sha == pr.head_sha)
            {
                match check.status.and_then(|s| v1::CheckStatus::try_from(s).ok()) {
                    Some(v1::CheckStatus::Failure | v1::CheckStatus::Cancelled) => {
                        push("check_failed", check.r#ref.clone().unwrap_or_default());
                    }
                    Some(v1::CheckStatus::Pending | v1::CheckStatus::Running) => {
                        push("check_pending", check.r#ref.clone().unwrap_or_default());
                    }
                    _ => {}
                }
            }
        }
        out
    }

    pub(crate) fn lane_gate(&self, node_id: &str) -> Option<v1::LaneGate> {
        let rec = self.nodes.get(node_id)?;
        let blockers = self.lane_blockers(node_id, true);
        let head = self
            .prs
            .values()
            .find(|p| p.lane_id == node_id)
            .map(|p| p.head_sha.clone())
            .or_else(|| rec.node.reviewed_sha.clone())
            .unwrap_or_default();
        Some(v1::LaneGate {
            target: Some(v1::Target {
                environment_id: self.env_id.clone(),
                node_id: Some(node_id.to_owned()),
                ..Default::default()
            }),
            eligible: blockers.is_empty(),
            target_revision: rec.node.revision,
            head_sha: head,
            blockers_ref: Some(self.r("lane_gate", node_id, rec.node.revision)),
            blocker_count: blockers.len() as u64,
        })
    }

    fn emit_node(&mut self, node_id: &str) -> Option<v1::Ref> {
        let rec = self.nodes.get_mut(node_id)?;
        rec.node.revision += 1;
        let node = rec.node.clone();
        let r = rref("plan_node", node_id, node.revision, &self.env_id);
        self.emit(Change::PlanNode(node));
        Some(r)
    }

    fn emit_finding(&mut self, id: &str) -> Option<v1::Ref> {
        let finding = self.findings.get_mut(id)?;
        bump(&mut finding.r#ref);
        let finding = finding.clone();
        let r = finding.r#ref.clone();
        self.emit(Change::Finding(finding));
        r
    }

    fn node_target(&self, ctx: &Ctx) -> Result<String, Rejection> {
        ctx.target
            .node_id
            .clone()
            .filter(|id| self.nodes.contains_key(id))
            .ok_or_else(|| issue(v1::IssueCode::NotFound))
    }

    /// Stops an agent: holds its backlog and releases its pin.
    pub(crate) fn stop_agent_now(&mut self, agent_id: &str) {
        let thread = self
            .agents
            .get(agent_id)
            .map(|a| a.agent.thread_id.clone())
            .unwrap_or_default();
        self.update_agent(agent_id, |rec| {
            rec.agent.state = Some(v1::AgentState::Stopped as i32);
            rec.agent.overlay = None;
        });
        let held: Vec<String> = self
            .queue
            .values()
            .filter(|q| q.thread_id == thread && !q.held)
            .map(|q| ref_id(&q.r#ref).to_owned())
            .collect();
        for id in held {
            if let Some(item) = self.queue.get_mut(&id) {
                item.held = true;
            }
            self.emit_queue(&id);
        }
        self.release_pin(agent_id, v1::RouteEventKind::Stopped, "stopped");
    }

    fn lease_used(&self, env: &str, resource: &str) -> u32 {
        self.leases
            .values()
            .filter(|l| l.environment_id == env && l.resource_key == resource)
            .map(|l| l.slots)
            .sum()
    }

    /// Grants a lease when capacity allows; returns the lease ID.
    pub(crate) fn try_acquire(
        &mut self,
        env: &str,
        resource: &str,
        holder: &str,
        slots: u32,
    ) -> Option<String> {
        let capacity = self
            .capacities
            .get(&(env.to_owned(), resource.to_owned()))
            .copied()
            .unwrap_or(0);
        if self.lease_used(env, resource) + slots > capacity {
            return None;
        }
        let id = self.next_id("lease");
        let fence = self.seq;
        self.leases.insert(
            id.clone(),
            v1::Lease {
                r#ref: Some(rref("lease", &id, 1, env)),
                environment_id: env.to_owned(),
                resource_key: resource.to_owned(),
                slots,
                holder_id: holder.to_owned(),
                fence,
                acquired_at: ts(self.now),
            },
        );
        let r = rref("lease", &id, 1, env);
        self.emit(Change::Invalidated(r));
        self.sync_gpu_slots(env, resource);
        Some(id)
    }

    pub(crate) fn release_lease_now(&mut self, lease_id: &str) -> bool {
        let Some(lease) = self.leases.remove(lease_id) else {
            return false;
        };
        let r = rref("lease", lease_id, 2, &lease.environment_id);
        self.emit(Change::Deleted(r));
        self.promote_waiters(&lease.environment_id, &lease.resource_key);
        self.sync_gpu_slots(&lease.environment_id, &lease.resource_key);
        true
    }

    fn promote_waiters(&mut self, env: &str, resource: &str) {
        let mut waiting: Vec<v1::Waiter> = self
            .waiters
            .values()
            .filter(|w| w.environment_id == env && w.resource_key == resource)
            .cloned()
            .collect();
        waiting.sort_by_key(|w| w.position);
        for waiter in waiting {
            if self
                .try_acquire(env, resource, &waiter.holder_id, waiter.slots)
                .is_none()
            {
                break;
            }
            self.waiters.remove(ref_id(&waiter.r#ref));
        }
    }

    /// Local /v1 inference slots mirror Studio GPU leases.
    fn sync_gpu_slots(&mut self, env: &str, resource: &str) {
        if resource != "gpu" || env != super::atlas::ENV_STUDIO {
            return;
        }
        let used = u64::from(self.lease_used(env, resource));
        if let Some(rec) = self.accounts.get_mut(super::atlas::ACCOUNT_STUDIO_GPU)
            && rec.account.slots_used != Some(used)
        {
            rec.account.slots_used = Some(used);
            bump(&mut rec.account.r#ref);
            let account = rec.account.clone();
            self.emit(Change::Account(account));
        }
    }
}

impl Shared {
    pub(crate) fn stage_batch(&self, req: v1::StageBatchRequest) -> R<v1::Receipt> {
        self.command("stage_batch", &req, req.meta.as_ref(), |w, ctx| {
            enum_of::<v1::StagePurpose>(req.purpose)?;
            if req.batch_id.is_empty() || req.chunk.len() > MAX_CHUNK {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let env = if ctx.target.environment_id.is_empty() {
                w.env_id.clone()
            } else {
                ctx.target.environment_id.clone()
            };
            let key = target_key(&ctx.target);
            if req.ordinal == 0 {
                if w.staged.contains_key(&req.batch_id) {
                    return Err(issue(v1::IssueCode::InvalidArgument));
                }
                w.staged.insert(
                    req.batch_id.clone(),
                    StagedBatch {
                        purpose: req.purpose,
                        environment_id: env.clone(),
                        target_key: key.clone(),
                        chunks: Default::default(),
                        sealed: None,
                    },
                );
            }
            let batch = w
                .staged
                .get_mut(&req.batch_id)
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            if batch.sealed.is_some()
                || batch.purpose != req.purpose
                || batch.chunks.len() as u64 != req.ordinal
            {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            if batch.environment_id != env || batch.target_key != key {
                return Err(issue(v1::IssueCode::PermissionDenied));
            }
            batch.chunks.insert(req.ordinal, req.chunk.clone());
            if !req.final_chunk {
                let r = rref("staged_chunk", &req.batch_id, req.ordinal + 1, &w.env_id);
                return Ok(Committed::accepted(r));
            }
            let body: Vec<u8> = batch.chunks.values().flatten().copied().collect();
            if staging::digest(&body) != req.digest {
                w.staged.remove(&req.batch_id);
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let sealed = rref("staged_batch", &req.batch_id, 1, &w.env_id);
            if let Some(batch) = w.staged.get_mut(&req.batch_id) {
                batch.sealed = Some(sealed.clone());
            }
            w.bodies.insert(req.batch_id.clone(), body);
            Ok(Committed::completed(sealed))
        })
    }

    pub(crate) fn archive_mission(&self, req: v1::ArchiveMissionRequest) -> R<v1::Receipt> {
        self.command("archive_mission", &req, req.meta.as_ref(), |w, ctx| {
            let id = ctx.target.mission_id.clone().unwrap_or_default();
            let rec = w
                .missions
                .get_mut(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            check_revision(ctx.expected_revision, ref_rev(&rec.mission.r#ref))?;
            rec.mission.archived = req.archived;
            bump(&mut rec.mission.r#ref);
            let mission = rec.mission.clone();
            let r = mission.r#ref.clone().unwrap_or_default();
            w.emit(Change::Mission(mission));
            Ok(Committed::completed(r))
        })
    }

    /// Enter sends only to an idle agent without backlog; busy Enter must queue.
    pub(crate) fn send(&self, req: v1::SendRequest) -> R<v1::Receipt> {
        self.command("send", &req, req.meta.as_ref(), |w, ctx| {
            let agent_id = w.ctx_agent(ctx)?;
            let stored_target = w.agent_stored_target(&agent_id);
            let rec = &w.agents[&agent_id];
            let thread = rec.agent.thread_id.clone();
            let idle = is_terminal(state_of(&rec.agent));
            if !idle || !w.thread_queue(&thread).is_empty() {
                return Err(blocked(w, "busy", &agent_id, 1));
            }
            let body = w.body_of_scoped(
                &req.message_ref,
                v1::StagePurpose::MessageBody,
                &stored_target,
            )?;
            let turn = w.next_id("turn");
            let r = w.append_transcript(
                &thread,
                &turn,
                "owner",
                String::from_utf8_lossy(&body).into_owned(),
            );
            w.update_agent(&agent_id, |rec| {
                rec.current_turn = turn.clone();
                rec.agent.state = Some(v1::AgentState::Running as i32);
            });
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn queue(&self, req: v1::QueueRequest) -> R<v1::Receipt> {
        self.command("queue", &req, req.meta.as_ref(), |w, ctx| {
            let agent_id = w.ctx_agent(ctx)?;
            let stored_target = w.agent_stored_target(&agent_id);
            check_revision(ctx.expected_revision, 0)?;
            let body = w.body_of_scoped(
                &req.message_ref,
                v1::StagePurpose::MessageBody,
                &stored_target,
            )?;
            let thread = w.agents[&agent_id].agent.thread_id.clone();
            let id = w.next_id("queue");
            let body_id = format!("body-{id}");
            w.bodies.insert(body_id.clone(), body);
            let order_key = format!("q{:08}", w.seq);
            let item = v1::QueueItem {
                r#ref: Some(w.r("queue_item", &id, 1)),
                thread_id: thread,
                order_key,
                message_ref: Some(w.r("message", &body_id, 1)),
                origin_device: ctx.device_id.clone(),
                held: false,
                claim_id: None,
            };
            let r = item.r#ref.clone().unwrap_or_default();
            w.queue.insert(id, item.clone());
            w.emit(Change::QueueItem(item));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn edit_queue(&self, req: v1::EditQueueRequest) -> R<v1::Receipt> {
        use v1::edit_queue_request::Edit;
        self.command("edit_queue", &req, req.meta.as_ref(), |w, ctx| {
            let item = w
                .queue
                .get(&req.item_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            check_revision(ctx.expected_revision, ref_rev(&item.r#ref))?;
            let stored_target = v1::Target {
                environment_id: w.env_id.clone(),
                mission_id: w.thread_mission(&item.thread_id),
                thread_id: Some(item.thread_id.clone()),
                entity_id: Some(req.item_id.clone()),
                ..Default::default()
            };
            let entity_ok = non_empty(&ctx.target.entity_id).is_none_or(|id| id == req.item_id);
            let thread_ok =
                non_empty(&ctx.target.thread_id).is_none_or(|thread| thread == item.thread_id);
            let mission_ok = non_empty(&ctx.target.mission_id)
                .is_none_or(|mission| stored_target.mission_id.as_deref() == Some(mission));
            if !entity_ok || !thread_ok || !mission_ok {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            if item.claim_id.is_some() {
                return Err(blocked(w, "queue_claimed", &req.item_id, 1));
            }
            match req
                .edit
                .clone()
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?
            {
                Edit::ReplaceMessageRef(r) => {
                    let body =
                        w.body_of_scoped(&Some(r), v1::StagePurpose::MessageBody, &stored_target)?;
                    let body_id = format!("body-{}-{}", req.item_id, w.seq + 1);
                    w.seq += 1;
                    w.bodies.insert(body_id.clone(), body);
                    let r = w.r("message", &body_id, 1);
                    if let Some(item) = w.queue.get_mut(&req.item_id) {
                        item.message_ref = Some(r);
                    }
                    w.emit_queue(&req.item_id);
                }
                Edit::SetHeld(held) => {
                    if let Some(item) = w.queue.get_mut(&req.item_id) {
                        item.held = held;
                    }
                    w.emit_queue(&req.item_id);
                }
                Edit::Remove(_) => {
                    w.delete_queue(&req.item_id);
                    return Ok(Committed::completed(w.r(
                        "queue_item",
                        &req.item_id,
                        ref_rev(&item.r#ref) + 1,
                    )));
                }
                Edit::Move(_) => {
                    let mut order: Vec<String> = w
                        .thread_queue(&item.thread_id)
                        .iter()
                        .map(|q| ref_id(&q.r#ref).to_owned())
                        .filter(|id| id != &req.item_id)
                        .collect();
                    let at = match &req.before_id {
                        Some(before) => order
                            .iter()
                            .position(|id| id == before)
                            .ok_or_else(|| issue(v1::IssueCode::NotFound))?,
                        None => order.len(),
                    };
                    order.insert(at, req.item_id.clone());
                    for (index, id) in order.iter().enumerate() {
                        let key = format!("k{index:06}");
                        let changed = w.queue.get_mut(id).is_some_and(|q| {
                            let changed = q.order_key != key;
                            q.order_key = key;
                            changed
                        });
                        if changed {
                            w.emit_queue(id);
                        }
                    }
                }
            }
            let r = w
                .queue
                .get(&req.item_id)
                .and_then(|q| q.r#ref.clone())
                .unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    /// Steering targets the named active turn; a stale turn is rejected so the draft is preserved.
    pub(crate) fn steer(&self, req: v1::SteerRequest) -> R<v1::Receipt> {
        self.command("steer", &req, req.meta.as_ref(), |w, ctx| {
            let agent_id = w.ctx_agent(ctx)?;
            let method = enum_of::<v1::SteerMethod>(req.method)?;
            let rec = &w.agents[&agent_id];
            if rec.current_turn != req.turn_id
                || state_of(&rec.agent) != Some(v1::AgentState::Running)
            {
                return Err(issue(v1::IssueCode::StaleTurn));
            }
            let thread = rec.agent.thread_id.clone();
            let body = match &req.promote_item_id {
                Some(item_id) => {
                    let item = w
                        .queue
                        .get(item_id)
                        .filter(|q| q.thread_id == thread && q.claim_id.is_none())
                        .cloned()
                        .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
                    let body = w.body_of_scoped(
                        &item.message_ref,
                        v1::StagePurpose::MessageBody,
                        &ctx.target,
                    )?;
                    w.delete_queue(item_id);
                    body
                }
                None => {
                    w.body_of_scoped(&req.message_ref, v1::StagePurpose::MessageBody, &ctx.target)?
                }
            };
            let turn = match method {
                v1::SteerMethod::SendNow => req.turn_id.clone(),
                v1::SteerMethod::SafeRestart => w.next_id("turn"),
            };
            let r = w.append_transcript(
                &thread,
                &turn,
                "owner",
                String::from_utf8_lossy(&body).into_owned(),
            );
            if turn != req.turn_id {
                w.update_agent(&agent_id, |rec| rec.current_turn = turn.clone());
            }
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn answer_request(&self, req: v1::AnswerRequestRequest) -> R<v1::Receipt> {
        use v1::owner_request::Body;
        use v1::request_answer::Answer;
        self.command("answer_request", &req, req.meta.as_ref(), |w, ctx| {
            let request = w
                .requests
                .get(&req.request_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if let Some(resolution) = &request.resolution {
                let mut conflict = revision_conflict(ref_rev(&request.r#ref));
                conflict.winner =
                    Some(w.r("device", &resolution.device_id, ref_rev(&request.r#ref)));
                return Err(conflict);
            }
            check_revision(ctx.expected_revision, ref_rev(&request.r#ref))?;
            let answer = req
                .answer
                .clone()
                .and_then(|a| a.answer)
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            let valid = match (&request.body, &answer) {
                (Some(Body::Decision(d)), Answer::OptionKey(key)) => {
                    d.options.iter().any(|o| &o.option_key == key)
                }
                (Some(Body::Decision(_) | Body::Escalation(_)), Answer::CustomRef(r)) => w
                    .body_of_scoped(&Some(r.clone()), v1::StagePurpose::MessageBody, &ctx.target)
                    .is_ok(),
                (Some(Body::Approval(_) | Body::Grant(_)), Answer::Approval(decision)) => {
                    v1::ApprovalDecision::try_from(*decision).is_ok()
                }
                (Some(Body::FailedCi(_)), Answer::OptionKey(_)) => true,
                _ => false,
            };
            if !valid {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let now = w.now;
            let request = w
                .requests
                .get_mut(&req.request_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            request.resolution = Some(v1::RequestResolution {
                actor_id: "principal-owner".to_owned(),
                device_id: ctx.device_id.clone(),
                resolved_at: ts(now),
                answer: req.answer.clone(),
            });
            bump(&mut request.r#ref);
            let request = request.clone();
            let r = request.r#ref.clone().unwrap_or_default();
            let source = request.source_id.clone();
            w.emit(Change::OwnerRequest(request));
            let waiting_on_owner = w
                .agents
                .get(&source)
                .is_some_and(|a| state_of(&a.agent) == Some(v1::AgentState::NeedsYou));
            let still_open = w
                .requests
                .values()
                .any(|r| r.source_id == source && r.resolution.is_none());
            if waiting_on_owner && !still_open {
                w.update_agent(&source, |rec| {
                    rec.agent.state = Some(v1::AgentState::Running as i32)
                });
            } else if let Some(mission) = w.agent_mission(&source) {
                w.refresh_mission(&mission);
            }
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn update_todo(&self, req: v1::UpdateTodoRequest) -> R<v1::Receipt> {
        use v1::{TodoAction as A, TodoState as S};
        self.command("update_todo", &req, req.meta.as_ref(), |w, ctx| {
            let action = enum_of::<A>(req.action)?;
            let todo = w
                .todos
                .get_mut(&req.todo_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            check_revision(ctx.expected_revision, ref_rev(&todo.r#ref))?;
            let state = match action {
                A::Start | A::Unblock => S::InProgress,
                A::Complete => S::Done,
                A::Block => S::Blocked,
                A::Cancel => S::Cancelled,
                A::Reopen => S::Pending,
            };
            todo.state = Some(state as i32);
            todo.reason = req.reason.clone();
            todo.unblock_when = req.unblock_when.clone();
            bump(&mut todo.r#ref);
            let r = todo.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn stop_agent(&self, req: v1::StopAgentRequest) -> R<v1::Receipt> {
        self.command("stop_agent", &req, req.meta.as_ref(), |w, ctx| {
            let agent_id = w.ctx_agent(ctx)?;
            let rec = &w.agents[&agent_id];
            if rec.current_turn != req.turn_id {
                return Err(issue(v1::IssueCode::StaleTurn));
            }
            if is_terminal(state_of(&rec.agent)) {
                return Err(blocked(w, "already_terminal", &agent_id, 1));
            }
            w.stop_agent_now(&agent_id);
            Ok(Committed::completed(
                w.agents[&agent_id].agent.r#ref.clone().unwrap_or_default(),
            ))
        })
    }

    pub(crate) fn stop_subtree(&self, req: v1::StopSubtreeRequest) -> R<v1::Receipt> {
        self.command("stop_subtree", &req, req.meta.as_ref(), |w, _| {
            let root = ref_id(&req.scope_ref).to_owned();
            if !w.agents.contains_key(&root) {
                return Err(issue(v1::IssueCode::NotFound));
            }
            let ids: Vec<String> = w
                .agents
                .values()
                .filter(|a| w.descends_from(&a.agent, &root) && !is_terminal(state_of(&a.agent)))
                .map(|a| ref_id(&a.agent.r#ref).to_owned())
                .collect();
            for id in &ids {
                w.stop_agent_now(id);
            }
            Ok(Committed::completed(w.r("agent", &root, 0)))
        })
    }

    pub(crate) fn stop_all(&self, req: v1::StopAllRequest) -> R<v1::Receipt> {
        self.command("stop_all", &req, req.meta.as_ref(), |w, _| {
            let mission = ref_id(&req.scope_ref).to_owned();
            if !w.missions.contains_key(&mission) {
                return Err(issue(v1::IssueCode::NotFound));
            }
            let ids: Vec<String> = w
                .agents
                .values()
                .filter(|a| a.mission_id == mission && !is_terminal(state_of(&a.agent)))
                .map(|a| ref_id(&a.agent.r#ref).to_owned())
                .collect();
            for id in &ids {
                w.stop_agent_now(id);
            }
            Ok(Committed::completed(w.r("mission", &mission, 0)))
        })
    }

    /// Pause Tree waits for every participating machine; an unreachable host leaves the pause pending.
    pub(crate) fn pause_tree(&self, req: v1::PauseTreeRequest) -> R<v1::Receipt> {
        self.command("pause_tree", &req, req.meta.as_ref(), |w, ctx| {
            let id = ctx.target.mission_id.clone().unwrap_or_default();
            if !w.missions.contains_key(&id) {
                return Err(issue(v1::IssueCode::NotFound));
            }
            let hosts: BTreeSet<String> = w
                .agents
                .values()
                .filter(|a| a.mission_id == id && !is_terminal(state_of(&a.agent)))
                .map(|a| a.agent.execution_environment_id.clone())
                .collect();
            let pending = hosts.iter().any(|h| w.host_unreachable.contains(h));
            let phase = if pending {
                v1::PausePhase::PausePending
            } else {
                v1::PausePhase::Paused
            };
            let rec = w
                .missions
                .get_mut(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            rec.mission.pause_phase = Some(phase as i32);
            let rev = bump(&mut rec.mission.r#ref);
            rec.checkpoint = (phase == v1::PausePhase::Paused).then(|| MissionCheckpoint {
                checkpoint_id: format!("ckpt-{id}-{rev}"),
                mission_revision: rev,
                owner_epoch: rec.owner_epoch,
            });
            let mission = rec.mission.clone();
            let r = mission.r#ref.clone().unwrap_or_default();
            w.emit(Change::Mission(mission));
            Ok(if pending {
                Committed::accepted(r)
            } else {
                Committed::completed(r)
            })
        })
    }

    pub(crate) fn resume_tree(&self, req: v1::ResumeTreeRequest) -> R<v1::Receipt> {
        self.command("resume_tree", &req, req.meta.as_ref(), |w, ctx| {
            let id = ctx.target.mission_id.clone().unwrap_or_default();
            let rec = w
                .missions
                .get_mut(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            rec.mission.pause_phase = Some(v1::PausePhase::Live as i32);
            rec.checkpoint = None;
            bump(&mut rec.mission.r#ref);
            let mission = rec.mission.clone();
            let r = mission.r#ref.clone().unwrap_or_default();
            w.emit(Change::Mission(mission));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn set_watcher(&self, req: v1::SetWatcherRequest) -> R<v1::Receipt> {
        self.command("set_watcher", &req, req.meta.as_ref(), |w, _| {
            let action = enum_of::<v1::WatcherAction>(req.action)?;
            let rule = ref_id(&req.rule_ref).to_owned();
            let id = w
                .watchers
                .iter()
                .find(|(_, watcher)| ref_id(&watcher.rule_ref) == rule)
                .map(|(id, _)| id.clone())
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if action == v1::WatcherAction::Remove {
                w.watchers.remove(&id);
                let r = w.r("watcher", &id, 0);
                w.emit(Change::Deleted(r.clone()));
                return Ok(Committed::completed(r));
            }
            let watcher = w
                .watchers
                .get_mut(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            watcher.enabled = action == v1::WatcherAction::Enable;
            bump(&mut watcher.r#ref);
            let r = watcher.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn kill_process(&self, req: v1::KillProcessRequest) -> R<v1::Receipt> {
        self.command("kill_process", &req, req.meta.as_ref(), |w, _| {
            let id = ref_id(&req.process_ref).to_owned();
            let process = w
                .processes
                .get(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if process.start_identity != req.start_identity {
                return Err(issue(v1::IssueCode::OwnershipUncertain));
            }
            w.processes.remove(&id);
            let r = w.r("process", &id, 2);
            w.emit(Change::Deleted(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn edit_node(&self, req: v1::EditNodeRequest) -> R<v1::Receipt> {
        self.command("edit_node", &req, req.meta.as_ref(), |w, ctx| {
            let node_id = w.node_target(ctx)?;
            check_revision(ctx.expected_revision, w.nodes[&node_id].node.revision)?;
            let body =
                w.body_of_scoped(&req.patch_ref, v1::StagePurpose::NodePatch, &ctx.target)?;
            let patch = v1::PlanNode::decode(body.as_slice())
                .map_err(|_| issue(v1::IssueCode::InvalidArgument))?;
            let rec = w
                .nodes
                .get_mut(&node_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if !patch.owner.is_empty() {
                rec.node.owner = patch.owner;
            }
            if patch.exclusive_resource.is_some() {
                rec.node.exclusive_resource = patch.exclusive_resource;
            }
            let r = w.emit_node(&node_id).unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    /// File grants are atomic across canonical paths; any held path rejects the whole grant.
    pub(crate) fn grant_files(&self, req: v1::GrantFilesRequest) -> R<v1::Receipt> {
        self.command("grant_files", &req, req.meta.as_ref(), |w, ctx| {
            let node_id = w.node_target(ctx)?;
            let mut paths: Vec<String> = req.paths.clone();
            if req.batch_ref.is_some() {
                if !paths.is_empty() {
                    return Err(issue(v1::IssueCode::InvalidArgument));
                }
                let body = w.body_of_scoped(
                    &req.batch_ref,
                    v1::StagePurpose::FileGrantPaths,
                    &ctx.target,
                )?;
                paths = String::from_utf8_lossy(&body)
                    .lines()
                    .map(str::to_owned)
                    .collect();
            }
            paths.retain(|p| !p.is_empty());
            paths.sort();
            paths.dedup();
            if paths.is_empty() {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let conflicts: Vec<v1::FileLock> = w
                .file_locks
                .values()
                .filter(|l| {
                    l.repo_id == req.repo_id
                        && paths.contains(&l.canonical_path)
                        && l.holder_lane_id != node_id
                })
                .cloned()
                .collect();
            if let Some(first) = conflicts.first() {
                let blocked_ref = w.r("plan_node", &node_id, 0);
                let set: Vec<v1::Blocker> = conflicts
                    .iter()
                    .map(|l| v1::Blocker {
                        r#ref: Some(w.r(
                            "blocker",
                            &format!("{}:{}", ctx.request_id, ref_id(&l.r#ref)),
                            1,
                        )),
                        blocked: Some(blocked_ref.clone()),
                        blocking: l.r#ref.clone(),
                        reason_code: "file_locked".to_owned(),
                    })
                    .collect();
                w.blocker_sets.insert(ctx.request_id.clone(), set);
                let mut out = blocked(w, "file_conflict", &ctx.request_id, conflicts.len() as u64);
                out.winner = first.r#ref.clone();
                return Err(out);
            }
            let grant = w.next_id("grant");
            let grant_ref = w.r("grant", &grant, 1);
            for path in paths {
                let id = w.next_id("lock");
                w.file_locks.insert(
                    id.clone(),
                    v1::FileLock {
                        r#ref: Some(w.r("file_lock", &id, 1)),
                        repo_id: req.repo_id.clone(),
                        canonical_path: path,
                        holder_lane_id: node_id.clone(),
                        ownership_version: req.ownership_version,
                        grant_ref: Some(grant_ref.clone()),
                        acquired_at: ts(w.now),
                    },
                );
            }
            w.emit(Change::Invalidated(w.r("file_lock", &grant, 1)));
            Ok(Committed::completed(grant_ref))
        })
    }

    pub(crate) fn release_files(&self, req: v1::ReleaseFilesRequest) -> R<v1::Receipt> {
        self.command("release_files", &req, req.meta.as_ref(), |w, _| {
            let grant = ref_id(&req.grant_ref).to_owned();
            let ids: Vec<String> = w
                .file_locks
                .iter()
                .filter(|(_, l)| ref_id(&l.grant_ref) == grant)
                .map(|(id, _)| id.clone())
                .collect();
            if ids.is_empty() {
                return Err(issue(v1::IssueCode::NotFound));
            }
            for id in ids {
                w.file_locks.remove(&id);
            }
            let r = w.r("grant", &grant, 2);
            w.emit(Change::Invalidated(w.r("file_lock", &grant, 2)));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn plan_verify_lane(&self, req: v1::PlanVerifyLaneRequest) -> R<v1::Receipt> {
        self.command("plan_verify_lane", &req, req.meta.as_ref(), |w, ctx| {
            let node_id = w.node_target(ctx)?;
            let failing = w
                .lane_blockers(&node_id, true)
                .iter()
                .any(|b| b.reason_code == "check_failed");
            let id = w.next_id("landing");
            let state = if failing {
                v1::LandingStageState::Failed
            } else {
                v1::LandingStageState::Succeeded
            };
            let stage = v1::LandingStage {
                r#ref: Some(w.r("landing_stage", &id, 1)),
                lane_id: node_id.clone(),
                repo_id: "atlas-app".to_owned(),
                kind: Some(v1::LandingStageKind::Verify as i32),
                state: Some(state as i32),
                head_sha: req.head_sha.clone(),
                receipt_ref: Some(w.r("receipt", &ctx.request_id, 1)),
            };
            let r = stage.r#ref.clone().unwrap_or_default();
            w.landing_stages.insert(id, stage);
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    /// Materializes typed follow-ups as untriaged findings; rotates the review slot after its third verdict.
    pub(crate) fn review_submit(&self, req: v1::ReviewSubmitRequest) -> R<v1::Receipt> {
        self.command("review_submit", &req, req.meta.as_ref(), |w, ctx| {
            let node_id = w.node_target(ctx)?;
            let node = w.nodes[&node_id].node.clone();
            check_revision(ctx.expected_revision, node.revision)?;
            if req.review_generation != node.review_generation {
                return Err(revision_conflict(node.review_generation));
            }
            let verdict = req
                .verdict
                .clone()
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            let decision = enum_of::<v1::Verdict>(verdict.verdict)?;
            if let Some(pr) = w.prs.values().find(|p| p.lane_id == node_id)
                && pr.head_sha != req.reviewed_sha
            {
                return Err(issue(v1::IssueCode::StaleTurn));
            }
            let mut follow_ups = verdict.follow_ups.clone();
            let mut blocking = verdict.blocking_findings.clone();
            if verdict.batch_ref.is_some() {
                let body = w.body_of_scoped(
                    &verdict.batch_ref,
                    v1::StagePurpose::ReviewVerdict,
                    &ctx.target,
                )?;
                let sealed = v1::ReviewVerdict::decode(body.as_slice())
                    .map_err(|_| issue(v1::IssueCode::InvalidArgument))?;
                follow_ups.extend(sealed.follow_ups);
                blocking.extend(sealed.blocking_findings);
            }
            for follow_up in &follow_ups {
                enum_of::<v1::FollowUpKind>(follow_up.kind)?;
            }
            for finding in &blocking {
                enum_of::<v1::Severity>(finding.severity)?;
            }
            if decision == v1::Verdict::Approve && !blocking.is_empty() {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let review_id = w.next_id("review");
            for follow_up in follow_ups {
                let id = w.next_id("finding");
                let lane = if follow_up.affected_node_id.is_empty() {
                    node_id.clone()
                } else {
                    follow_up.affected_node_id
                };
                w.findings.insert(
                    id.clone(),
                    v1::Finding {
                        r#ref: Some(w.r("finding", &id, 0)),
                        lane_id: lane,
                        review_id: review_id.clone(),
                        reviewed_sha: req.reviewed_sha.clone(),
                        kind: follow_up.kind,
                        summary: follow_up.summary,
                        evidence_ref: follow_up.evidence_ref,
                        severity: None,
                        state: Some(v1::FindingState::Open as i32),
                        disposition: None,
                        actor_id: None,
                        reason: None,
                        revisit_when: None,
                        prerequisite: None,
                    },
                );
                w.emit_finding(&id);
            }
            for finding in blocking {
                let id = w.next_id("finding");
                let lane = if finding.affected_node_id.is_empty() {
                    node_id.clone()
                } else {
                    finding.affected_node_id
                };
                w.findings.insert(
                    id.clone(),
                    v1::Finding {
                        r#ref: Some(w.r("finding", &id, 0)),
                        lane_id: lane,
                        review_id: review_id.clone(),
                        reviewed_sha: req.reviewed_sha.clone(),
                        kind: None,
                        summary: finding.summary,
                        evidence_ref: finding.evidence_ref,
                        severity: finding.severity,
                        state: Some(v1::FindingState::Open as i32),
                        disposition: None,
                        actor_id: None,
                        reason: None,
                        revisit_when: None,
                        prerequisite: None,
                    },
                );
                w.emit_finding(&id);
            }
            let rec = w
                .nodes
                .get_mut(&node_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            rec.node.verdict = Some(decision as i32);
            rec.node.reviewed_sha = Some(req.reviewed_sha.clone());
            rec.node.review_count += 1;
            if rec.node.review_count % 3 == 0 {
                rec.node.review_slot_id =
                    Some(format!("slot-{node_id}-{}", rec.node.review_count / 3 + 1));
            }
            let r = w.emit_node(&node_id).unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn triage_finding(&self, req: v1::TriageFindingRequest) -> R<v1::Receipt> {
        self.command("triage_finding", &req, req.meta.as_ref(), |w, ctx| {
            let id = ctx.target.entity_id.clone().unwrap_or_default();
            let finding = w
                .findings
                .get(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            check_revision(ctx.expected_revision, ref_rev(&finding.r#ref))?;
            let disposition = enum_of::<v1::TriageDisposition>(req.disposition)?;
            let valid = match disposition {
                v1::TriageDisposition::Deferred => {
                    req.reason.as_ref().is_some_and(|r| !r.is_empty())
                }
                v1::TriageDisposition::BoundLane => req.prerequisite.is_some(),
                v1::TriageDisposition::FixNow | v1::TriageDisposition::HotfixSpawned => true,
            };
            if !valid {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let finding = w
                .findings
                .get_mut(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            finding.disposition = Some(disposition as i32);
            finding.actor_id = Some(if ctx.device_id.is_empty() {
                "principal-owner".to_owned()
            } else {
                ctx.device_id.clone()
            });
            finding.reason = req.reason.clone();
            finding.revisit_when = req.revisit_when.clone();
            finding.prerequisite = req.prerequisite.clone();
            finding.state = Some(match disposition {
                v1::TriageDisposition::Deferred => v1::FindingState::Deferred,
                _ => v1::FindingState::Assigned,
            } as i32);
            let r = w.emit_finding(&id).unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn update_finding(&self, req: v1::UpdateFindingRequest) -> R<v1::Receipt> {
        self.command("update_finding", &req, req.meta.as_ref(), |w, ctx| {
            let id = ctx.target.entity_id.clone().unwrap_or_default();
            let state = enum_of::<v1::FindingState>(req.state)?;
            let finding = w
                .findings
                .get_mut(&id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            check_revision(ctx.expected_revision, ref_rev(&finding.r#ref))?;
            finding.state = Some(state as i32);
            if req.evidence_ref.is_some() {
                finding.evidence_ref = req.evidence_ref.clone();
            }
            let r = w.emit_finding(&id).unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn mark_done(&self, req: v1::MarkDoneRequest) -> R<v1::Receipt> {
        self.command("mark_done", &req, req.meta.as_ref(), |w, ctx| {
            let node_id = w.node_target(ctx)?;
            check_revision(ctx.expected_revision, w.nodes[&node_id].node.revision)?;
            let blockers = w.lane_blockers(&node_id, false);
            if !blockers.is_empty() {
                return Err(blocked(w, "mark_done", &node_id, blockers.len() as u64));
            }
            if let Some(rec) = w.nodes.get_mut(&node_id) {
                rec.done = true;
            }
            let r = w.emit_node(&node_id).unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    /// Lands only an eligible lane at its exact head; every stage is keyed by repository and attested head.
    pub(crate) fn land_lane(&self, req: v1::LandLaneRequest) -> R<v1::Receipt> {
        self.command("land_lane", &req, req.meta.as_ref(), |w, ctx| {
            let node_id = w.node_target(ctx)?;
            check_revision(ctx.expected_revision, w.nodes[&node_id].node.revision)?;
            let blockers = w.lane_blockers(&node_id, true);
            if !blockers.is_empty() {
                return Err(blocked(w, "lane_gate", &node_id, blockers.len() as u64));
            }
            let pr_id = w.prs.values().find(|p| p.lane_id == node_id).map(|p| {
                (
                    ref_id(&p.r#ref).to_owned(),
                    p.head_sha.clone(),
                    p.repo_id.clone(),
                )
            });
            let (repo, head) = match &pr_id {
                Some((_, head, repo)) => (repo.clone(), head.clone()),
                None => ("atlas-app".to_owned(), req.head_sha.clone()),
            };
            if head != req.head_sha {
                return Err(blocked(w, "lane_gate", &node_id, 1));
            }
            for kind in [
                v1::LandingStageKind::Verify,
                v1::LandingStageKind::Queue,
                v1::LandingStageKind::Merge,
                v1::LandingStageKind::Cleanup,
            ] {
                let id = w.next_id("landing");
                w.landing_stages.insert(
                    id.clone(),
                    v1::LandingStage {
                        r#ref: Some(w.r("landing_stage", &id, 1)),
                        lane_id: node_id.clone(),
                        repo_id: repo.clone(),
                        kind: Some(kind as i32),
                        state: Some(v1::LandingStageState::Succeeded as i32),
                        head_sha: head.clone(),
                        receipt_ref: Some(w.r("receipt", &ctx.request_id, 1)),
                    },
                );
            }
            if let Some((pr, _, _)) = &pr_id
                && let Some(pr) = w.prs.get_mut(pr)
            {
                pr.queue_state = Some(v1::MergeQueueState::Merged as i32);
                bump(&mut pr.r#ref);
                let r = pr.r#ref.clone().unwrap_or_default();
                w.emit(Change::Invalidated(r));
            }
            if let Some(rec) = w.nodes.get_mut(&node_id) {
                rec.done = true;
            }
            let r = w.emit_node(&node_id).unwrap_or_default();
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn retry_landing(&self, req: v1::RetryLandingRequest) -> R<v1::Receipt> {
        self.command("retry_landing", &req, req.meta.as_ref(), |w, _| {
            let stage_id = ref_id(&req.stage_receipt).to_owned();
            let stage = w
                .landing_stages
                .get(&stage_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            let unfinished = matches!(
                stage
                    .state
                    .and_then(|s| v1::LandingStageState::try_from(s).ok()),
                Some(
                    v1::LandingStageState::Failed
                        | v1::LandingStageState::Ambiguous
                        | v1::LandingStageState::Pending
                )
            );
            if !unfinished {
                return Err(blocked(w, "landing_finished", &stage_id, 0));
            }
            let blockers = w.lane_blockers(&stage.lane_id, true);
            let state = if blockers.is_empty() {
                v1::LandingStageState::Succeeded
            } else {
                v1::LandingStageState::Failed
            };
            let stage = w
                .landing_stages
                .get_mut(&stage_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            stage.state = Some(state as i32);
            bump(&mut stage.r#ref);
            let r = stage.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    /// Atomic `plan_compact`: an explicit manifest of verified nodes at their exact revisions, or nothing.
    pub(crate) fn compact_plan(&self, req: v1::CompactPlanRequest) -> R<v1::Receipt> {
        self.command("compact_plan", &req, req.meta.as_ref(), |w, ctx| {
            let milestone = ctx
                .target
                .entity_id
                .clone()
                .unwrap_or_else(|| req.milestone_id.clone());
            if milestone != req.milestone_id || !w.plan_milestones.contains_key(&milestone) {
                return Err(issue(v1::IssueCode::NotFound));
            }
            let selection = match (req.selection.is_empty(), &req.selection_ref) {
                (false, None) => req.selection.clone(),
                (true, Some(_)) => {
                    let body = w.body_of_scoped(
                        &req.selection_ref,
                        v1::StagePurpose::PlanCompactSelection,
                        &ctx.target,
                    )?;
                    staging::decode_rows::<v1::NodeRevisionPrecondition>(&body)
                        .map_err(|_| issue(v1::IssueCode::InvalidArgument))?
                }
                _ => return Err(issue(v1::IssueCode::InvalidArgument)),
            };
            let mut seen = BTreeSet::new();
            for pre in &selection {
                if pre.node_id.is_empty()
                    || pre.expected_revision == 0
                    || !seen.insert(pre.node_id.clone())
                {
                    return Err(issue(v1::IssueCode::InvalidArgument));
                }
                let rec = w
                    .nodes
                    .get(&pre.node_id)
                    .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
                check_revision(pre.expected_revision, rec.node.revision)?;
                let verified = rec.done || rec.node.verdict == Some(v1::Verdict::Approve as i32);
                let locked = w
                    .file_locks
                    .values()
                    .any(|l| l.holder_lane_id == pre.node_id);
                let leased =
                    rec.lease_holder || w.leases.values().any(|l| l.holder_id == pre.node_id);
                let untriaged = !w.lane_blockers(&pre.node_id, false).is_empty();
                if !verified || locked || leased || rec.unsettled_effect || untriaged {
                    let mut out = blocked(w, "plan_node", &pre.node_id, 1);
                    out.winner = Some(w.r("plan_node", &pre.node_id, rec.node.revision));
                    return Err(out);
                }
            }
            let mut next = w
                .archived
                .values()
                .filter(|a| a.milestone_id == milestone)
                .map(|a| a.range_ordinal)
                .max()
                .unwrap_or(0);
            for pre in &selection {
                let Some(rec) = w.nodes.remove(&pre.node_id) else {
                    continue;
                };
                next += 1;
                let id = format!("archived-{milestone}-{next:04}");
                w.archived.insert(
                    id.clone(),
                    v1::ArchivedNode {
                        r#ref: Some(w.r("archived_node", &id, 1)),
                        milestone_id: milestone.clone(),
                        node_id: pre.node_id.clone(),
                        range_ordinal: next,
                        final_revision: rec.node.revision,
                        kind: rec.node.kind,
                        reviewed_sha: rec.node.reviewed_sha.clone().unwrap_or_default(),
                        evidence_ref: Some(w.r(
                            "evidence",
                            &format!("evidence-{}", pre.node_id),
                            1,
                        )),
                    },
                );
                let r = w.r("plan_node", &pre.node_id, rec.node.revision + 1);
                w.emit(Change::Deleted(r));
            }
            let summary = w
                .plan_milestones
                .get_mut(&milestone)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            summary.archived_count += selection.len() as u64;
            bump(&mut summary.r#ref);
            let r = summary.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn watch_pr(&self, req: v1::WatchPrRequest) -> R<v1::Receipt> {
        self.command("watch_pr", &req, req.meta.as_ref(), |w, _| {
            let watcher = w
                .watchers
                .get_mut("watcher-prs")
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            watcher.enabled = req.enabled;
            bump(&mut watcher.r#ref);
            let r = watcher.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn reply(&self, req: v1::ReplyRequest) -> R<v1::Receipt> {
        self.command("reply", &req, req.meta.as_ref(), |w, ctx| {
            w.body_of_scoped(&req.message_ref, v1::StagePurpose::MessageBody, &ctx.target)?;
            let thread = w
                .threads
                .get(&req.thread_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            let head = w
                .prs
                .get(&thread.pr_id)
                .map(|p| p.head_sha.clone())
                .unwrap_or_default();
            if head != req.head_sha {
                return Err(issue(v1::IssueCode::StaleTurn));
            }
            let thread = w
                .threads
                .get_mut(&req.thread_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            thread.comment_count += 1;
            bump(&mut thread.r#ref);
            let r = thread.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn resolve_thread(&self, req: v1::ResolveThreadRequest) -> R<v1::Receipt> {
        self.command("resolve_thread", &req, req.meta.as_ref(), |w, _| {
            let thread = w
                .threads
                .get_mut(&req.thread_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            let pr_id = thread.pr_id.clone();
            let was = thread.resolved;
            thread.resolved = req.resolved;
            bump(&mut thread.r#ref);
            let r = thread.r#ref.clone().unwrap_or_default();
            if was != req.resolved
                && let Some(pr) = w.prs.get_mut(&pr_id)
            {
                pr.unresolved_count = if req.resolved {
                    pr.unresolved_count.saturating_sub(1)
                } else {
                    pr.unresolved_count + 1
                };
                bump(&mut pr.r#ref);
            }
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn acquire_lease(&self, req: v1::AcquireLeaseRequest) -> R<v1::Receipt> {
        self.command("acquire_lease", &req, req.meta.as_ref(), |w, ctx| {
            if req.slots == 0 || req.resource_key.is_empty() || req.holder_id.is_empty() {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let env = ctx
                .target
                .entity_id
                .clone()
                .unwrap_or_else(|| w.env_id.clone());
            if !w
                .capacities
                .contains_key(&(env.clone(), req.resource_key.clone()))
            {
                return Err(issue(v1::IssueCode::NotFound));
            }
            if let Some(id) = w.try_acquire(&env, &req.resource_key, &req.holder_id, req.slots) {
                return Ok(Committed::completed(rref("lease", &id, 1, &env)));
            }
            let id = w.next_id("waiter");
            let position = w
                .waiters
                .values()
                .filter(|x| x.environment_id == env && x.resource_key == req.resource_key)
                .count() as u64;
            w.waiters.insert(
                id.clone(),
                v1::Waiter {
                    r#ref: Some(rref("waiter", &id, 1, &env)),
                    environment_id: env.clone(),
                    resource_key: req.resource_key.clone(),
                    slots: req.slots,
                    holder_id: req.holder_id.clone(),
                    position,
                    queued_at: ts(w.now),
                },
            );
            let r = rref("waiter", &id, 1, &env);
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::accepted(r))
        })
    }

    pub(crate) fn release_lease(&self, req: v1::ReleaseLeaseRequest) -> R<v1::Receipt> {
        self.command("release_lease", &req, req.meta.as_ref(), |w, _| {
            let lease = w
                .leases
                .get(&req.lease_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            if lease.fence != req.fence {
                return Err(revision_conflict(lease.fence));
            }
            w.release_lease_now(&req.lease_id);
            Ok(Committed::completed(rref(
                "lease",
                &req.lease_id,
                2,
                &lease.environment_id,
            )))
        })
    }

    pub(crate) fn cancel_wait(&self, req: v1::CancelWaitRequest) -> R<v1::Receipt> {
        self.command("cancel_wait", &req, req.meta.as_ref(), |w, _| {
            let waiter = w
                .waiters
                .remove(&req.waiter_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            let r = rref("waiter", &req.waiter_id, 2, &waiter.environment_id);
            w.emit(Change::Deleted(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn revoke_device(&self, req: v1::RevokeDeviceRequest) -> R<v1::Receipt> {
        self.command("revoke_device", &req, req.meta.as_ref(), |w, _| {
            let device = w
                .devices
                .get_mut(&req.device_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            device.revoked = true;
            bump(&mut device.r#ref);
            let r = device.r#ref.clone().unwrap_or_default();
            w.emit(Change::Invalidated(r.clone()));
            Ok(Committed::completed(r))
        })
    }

    pub(crate) fn prepare_transfer(&self, req: v1::PrepareTransferRequest) -> R<v1::Receipt> {
        self.command("prepare_transfer", &req, req.meta.as_ref(), |w, ctx| {
            let mission_id = ctx
                .target
                .mission_id
                .clone()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            let rec = w
                .missions
                .get(&mission_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            let transfer = req
                .transfer_ref
                .clone()
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            verify_checkpoint(&rec, &transfer)?;
            if (ctx.target.owner_epoch != 0 && ctx.target.owner_epoch != rec.owner_epoch)
                || (ctx.expected_revision != 0 && ctx.expected_revision != rec.owner_epoch)
            {
                return Err(revision_conflict(rec.owner_epoch));
            }
            let destination_id = ctx
                .target
                .entity_id
                .clone()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            if destination_id == rec.execution_environment_id {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let destination = w
                .environments
                .get(&destination_id)
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            if destination.stale_since.is_some() || w.host_unreachable.contains(&destination_id) {
                return Err(issue(v1::IssueCode::OwnershipUncertain));
            }
            let next_fence = rec.owner_epoch + 1;
            let id = format!("handoff-{mission_id}-{next_fence}");
            let rev = w
                .handoffs
                .get(&id)
                .map(|existing| ref_rev(&existing.r#ref))
                .unwrap_or(0)
                + 1;
            let handoff_ref = w.r("handoffs", &id, rev);
            w.handoffs.insert(
                id.clone(),
                v1::Handoff {
                    r#ref: Some(handoff_ref.clone()),
                    mission_id,
                    source_environment_id: rec.execution_environment_id,
                    destination_environment_id: destination_id,
                    handoff_fence: next_fence,
                    state: Some(v1::HandoffState::Preparing as i32),
                    checkpoint_ref: Some(transfer),
                    started_at: ts(w.now),
                },
            );
            w.transfer_acknowledgments.remove(&id);
            Ok(Committed::accepted(handoff_ref))
        })
    }

    /// Only explicit handoff transfers execution authority, and only after pause, preparation and destination ack.
    pub(crate) fn handoff_mission(&self, req: v1::HandoffMissionRequest) -> R<v1::Receipt> {
        self.command("handoff_mission", &req, req.meta.as_ref(), |w, ctx| {
            let mission_id = ctx
                .target
                .mission_id
                .clone()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            let rec = w
                .missions
                .get(&mission_id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            let checkpoint = req
                .checkpoint_ref
                .clone()
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            verify_checkpoint(&rec, &checkpoint)?;
            if ctx.target.owner_epoch != 0 && ctx.target.owner_epoch != rec.owner_epoch {
                return Err(revision_conflict(rec.owner_epoch));
            }
            if req.handoff_fence != rec.owner_epoch + 1 {
                return Err(revision_conflict(rec.owner_epoch));
            }
            if req.destination_id.is_empty() || req.destination_id == rec.execution_environment_id {
                return Err(issue(v1::IssueCode::InvalidArgument));
            }
            let destination = w
                .environments
                .get(&req.destination_id)
                .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
            if destination.stale_since.is_some() || w.host_unreachable.contains(&req.destination_id)
            {
                return Err(issue(v1::IssueCode::OwnershipUncertain));
            }
            if rec.mission.pause_phase != Some(v1::PausePhase::Paused as i32) {
                return Err(issue(v1::IssueCode::GateBlocked));
            }
            let id = format!("handoff-{mission_id}-{}", req.handoff_fence);
            let mut handoff = w
                .handoffs
                .get(&id)
                .cloned()
                .ok_or_else(|| issue(v1::IssueCode::GateBlocked))?;
            let prepared_matches = handoff.state == Some(v1::HandoffState::Preparing as i32)
                && handoff.destination_environment_id == req.destination_id
                && handoff.checkpoint_ref.as_ref().is_some_and(|cp| {
                    cp.id == checkpoint.id
                        && cp.kind == checkpoint.kind
                        && cp.revision == checkpoint.revision
                });
            if !prepared_matches {
                return Err(issue(v1::IssueCode::GateBlocked));
            }
            let prep_rev = ref_rev(&handoff.r#ref);
            let expected = TransferAck {
                destination_environment_id: req.destination_id.clone(),
                preparation_revision: prep_rev,
                checkpoint_id: checkpoint.id.clone(),
                handoff_fence: req.handoff_fence,
            };
            if w.transfer_acknowledgments.get(&id) != Some(&expected) {
                return Err(Box::new(v1::Issue {
                    code: Some(v1::IssueCode::GateBlocked as i32),
                    blockers: Some(w.r(TRANSFER_ACK_KIND, &id, prep_rev)),
                    blocker_count: Some(1),
                    ..Default::default()
                }));
            }
            w.transfer_acknowledgments.remove(&id);
            handoff.state = Some(v1::HandoffState::Fenced as i32);
            handoff.checkpoint_ref = Some(checkpoint);
            handoff.started_at = ts(w.now);
            bump(&mut handoff.r#ref);
            let result = handoff.r#ref.clone().unwrap_or_default();
            w.handoffs.insert(id, handoff);
            let rec = w
                .missions
                .get_mut(&mission_id)
                .ok_or_else(|| issue(v1::IssueCode::NotFound))?;
            rec.owner_epoch = req.handoff_fence;
            rec.execution_environment_id = req.destination_id.clone();
            rec.checkpoint = None;
            bump(&mut rec.mission.r#ref);
            let mission = rec.mission.clone();
            w.emit(Change::Mission(mission));
            Ok(Committed::accepted(result))
        })
    }
}

fn verify_checkpoint(rec: &MissionRec, reference: &v1::Ref) -> Result<(), Rejection> {
    let recorded = rec
        .checkpoint
        .as_ref()
        .ok_or_else(|| issue(v1::IssueCode::InvalidArgument))?;
    let verified = reference.kind == CHECKPOINT_KIND
        && reference.id == recorded.checkpoint_id
        && reference.revision == recorded.mission_revision
        && (reference.environment_id.is_empty()
            || reference.environment_id == rec.execution_environment_id)
        && recorded.owner_epoch == rec.owner_epoch;
    if !verified {
        return Err(issue(v1::IssueCode::InvalidArgument));
    }
    Ok(())
}
