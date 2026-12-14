//! Thin tonic handlers: authenticate the actor, then call the same `AkortDaemon` service methods that
//! agents and Root watchers use. No policy lives here.

use std::sync::Arc;

use akort_proto::v1;
use akort_proto::v1::environment_service_server::EnvironmentService;
use akort_proto::v1::event_stream_service_server::EventStreamService;
use akort_proto::v1::mission_service_server::MissionService;
use akort_proto::v1::plan_service_server::PlanService;
use akort_proto::v1::pr_service_server::PrService;
use akort_proto::v1::routing_service_server::RoutingService;
use akort_proto::v1::search_service_server::SearchService;
use akort_proto::v1::tree_service_server::TreeService;
use tonic::{Request, Response, Status};

use crate::daemon::{Actor, AkortDaemon, Command};
use crate::state::{DaemonState, Entity, ref_id};
use crate::{mission, paging, plan_engine, scheduler, stream};

pub const ACTOR_HEADER: &str = "x-akort-actor";
pub const DEVICE_HEADER: &str = "x-akort-device";
pub const CREDENTIAL_HEADER: &str = "x-akort-credential";

#[derive(Clone)]
pub struct AkortService {
    daemon: Arc<AkortDaemon>,
}

impl AkortService {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self { daemon }
    }

    fn authenticate<T>(&self, request: &Request<T>) -> Result<Actor, Status> {
        let header = |name: &str| {
            request
                .metadata()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        let is_loopback = request
            .remote_addr()
            .is_none_or(|addr| addr.ip().is_loopback());
        self.daemon.authenticate(
            header(ACTOR_HEADER),
            header(DEVICE_HEADER),
            header(CREDENTIAL_HEADER),
            is_loopback,
        )
    }

    async fn submit<C: Command>(
        &self,
        request: Request<C>,
    ) -> Result<Response<v1::Receipt>, Status> {
        let actor = self.authenticate(&request)?;
        Ok(Response::new(
            self.daemon.submit(&actor, request.into_inner()).await?,
        ))
    }
}

fn all<T: Entity>(state: &DaemonState) -> Vec<(String, &T)> {
    state
        .rows::<T>()
        .iter()
        .map(|(key, row)| (key.clone(), row))
        .collect()
}

fn by<T: Entity>(state: &DaemonState, keep: impl Fn(&T) -> bool) -> Vec<(String, &T)> {
    state
        .rows::<T>()
        .iter()
        .filter(|(_, row)| keep(row))
        .map(|(key, row)| (key.clone(), row))
        .collect()
}

fn sorted<T>(mut rows: Vec<(String, &T)>) -> Vec<(String, &T)> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

fn window_target(window: &Option<v1::Window>) -> v1::Target {
    window
        .as_ref()
        .and_then(|w| w.target.clone())
        .unwrap_or_default()
}

fn opt(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or_default()
}

macro_rules! service {
    (
        $trait:ident;
        commands { $($cmd:ident($creq:ident);)* }
        lists { $($list:ident($lreq:ident) -> $lresp:ident |$ls:ident, $lr:ident| [$lscope:expr] $lrows:expr;)* }
        owned { $($olist:ident($oreq:ident) -> $oresp:ident |$os:ident, $or:ident, $oenv:ident| [$oscope:expr] $orows:expr;)* }
        custom { $($custom:item)* }
    ) => {
        #[tonic::async_trait]
        impl $trait for AkortService {
            $(
                async fn $cmd(&self, request: Request<v1::$creq>) -> Result<Response<v1::Receipt>, Status> {
                    self.submit(request).await
                }
            )*
            $(
                async fn $list(&self, request: Request<v1::$lreq>) -> Result<Response<v1::$lresp>, Status> {
                    let _actor = self.authenticate(&request)?;
                    let $lr = request.into_inner();
                    let cut = self.daemon.cut();
                    let (rows, page) = self.daemon.read(|$ls| {
                        let scope: String = $lscope;
                        let rows = $lrows;
                        paging::page(&cut, $lr.window.as_ref(), &scope, rows)
                    })?;
                    Ok(Response::new(v1::$lresp { rows, page: Some(page), at: Some(cut.cursor()) }))
                }
            )*
            $(
                async fn $olist(&self, request: Request<v1::$oreq>) -> Result<Response<v1::$oresp>, Status> {
                    let _actor = self.authenticate(&request)?;
                    let $or = request.into_inner();
                    let cut = self.daemon.cut();
                    let $oenv = cut.env.clone();
                    let (rows, page) = self.daemon.read(|$os| {
                        let scope: String = $oscope;
                        let owned = $orows;
                        let rows = owned.iter().map(|(key, row)| (key.clone(), row)).collect();
                        paging::page(&cut, $or.window.as_ref(), &scope, rows)
                    })?;
                    Ok(Response::new(v1::$oresp { rows, page: Some(page), at: Some(cut.cursor()) }))
                }
            )*
            $($custom)*
        }
    };
}

fn empty<T>() -> Vec<(String, T)> {
    Vec::new()
}

service! {
    MissionService;
    commands {
        stage_batch(StageBatchRequest);
        create_project(CreateProjectRequest);
        preview_import(PreviewImportRequest);
        stage_import(StageImportRequest);
        commit_import(CommitImportRequest);
        cancel_import(CancelImportRequest);
        remove_import(RemoveImportRequest);
        create_mission(CreateMissionRequest);
        archive_mission(ArchiveMissionRequest);
        send(SendRequest);
        queue(QueueRequest);
        edit_queue(EditQueueRequest);
        steer(SteerRequest);
        answer_request(AnswerRequestRequest);
        update_stage(UpdateStageRequest);
        update_todo(UpdateTodoRequest);
        ask_parent(AskParentRequest);
        escalate(EscalateRequest);
        set_permissions(SetPermissionsRequest);
    }
    lists {
        list_projects(ListProjectsRequest) -> ListProjectsResponse |s, _r| ["projects".into()] all::<v1::Project>(s);
        list_missions(ListMissionsRequest) -> ListMissionsResponse |s, _r| ["missions".into()] all::<v1::Mission>(s);
        list_waves(ListWavesRequest) -> ListWavesResponse |s, r| [format!("waves:{}", opt(&window_target(&r.window).entity_id))] {
            let parent = window_target(&r.window).entity_id.unwrap_or_default();
            by::<v1::Wave>(s, |wave| parent.is_empty() || wave.parent_id == parent)
        };
        list_transcript(ListTranscriptRequest) -> ListTranscriptResponse |s, r| [format!("transcript:{}", opt(&window_target(&r.window).thread_id))] {
            let thread = window_target(&r.window).thread_id.unwrap_or_default();
            sorted(s.rows::<v1::TranscriptItem>().values()
                .filter(|item| thread.is_empty() || item.thread_id == thread)
                .map(|item| (format!("{}/{:012}/{}", item.thread_id, item.ordinal, ref_id(&item.r#ref)), item))
                .collect())
        };
        list_queue(ListQueueRequest) -> ListQueueResponse |s, r| [format!("queue:{}", opt(&window_target(&r.window).thread_id))] {
            let thread = window_target(&r.window).thread_id.unwrap_or_default();
            sorted(s.rows::<v1::QueueItem>().values()
                .filter(|item| thread.is_empty() || item.thread_id == thread)
                .map(|item| (format!("{}/{}/{}", item.thread_id, item.order_key, ref_id(&item.r#ref)), item))
                .collect())
        };
        list_todos(ListTodosRequest) -> ListTodosResponse |s, r| [format!("todos:{}", opt(&window_target(&r.window).entity_id))] {
            let agent = window_target(&r.window).entity_id.unwrap_or_default();
            sorted(s.rows::<v1::Todo>().values()
                .filter(|todo| agent.is_empty() || todo.agent_id == agent)
                .map(|todo| (format!("{}/{:012}/{}", todo.agent_id, todo.ordinal, ref_id(&todo.r#ref)), todo))
                .collect())
        };
        list_requests(ListRequestsRequest) -> ListRequestsResponse |s, _r| ["requests".into()] {
            sorted(s.rows::<v1::OwnerRequest>().values()
                .map(|request| {
                    let created = request.created_at.as_ref().map(|t| t.seconds).unwrap_or_default();
                    let key = format!(
                        "{}{}{:020}/{}",
                        u8::from(request.resolution.is_some()),
                        u8::from(!request.blocking),
                        created,
                        ref_id(&request.r#ref)
                    );
                    (key, request)
                })
                .collect())
        };
    }
    owned {
        list_imports(ListImportsRequest) -> ListImportsResponse |_s, _r, _env| ["imports".into()] empty::<v1::ImportManifest>();
        list_import_items(ListImportItemsRequest) -> ListImportItemsResponse |_s, _r, _env| ["import_items".into()] empty::<v1::ImportItem>();
        list_markers(ListMarkersRequest) -> ListMarkersResponse |_s, _r, _env| ["markers".into()] empty::<v1::Marker>();
        list_stages(ListStagesRequest) -> ListStagesResponse |_s, _r, _env| ["stages".into()] empty::<v1::Stage>();
        list_checks(ListChecksRequest) -> ListChecksResponse |_s, _r, _env| ["checks".into()] empty::<v1::StageCheck>();
        list_artifacts(ListArtifactsRequest) -> ListArtifactsResponse |_s, _r, _env| ["artifacts".into()] empty::<v1::Artifact>();
        list_chunks(ListChunksRequest) -> ListChunksResponse |_s, _r, _env| ["chunks".into()] empty::<v1::Chunk>();
        list_blockers(ListBlockersRequest) -> ListBlockersResponse |s, r, env| [format!("blockers:{:?}", r.blockers.as_ref().map(|b| (&b.kind, &b.id)))] {
            let mut rows: Vec<(String, v1::Blocker)> = r
                .blockers
                .as_ref()
                .map(|reference| plan_engine::blockers_for(s, &env, reference))
                .unwrap_or_default()
                .into_iter()
                .map(|blocker| (ref_id(&blocker.r#ref), blocker))
                .collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            rows
        };
    }
    custom {
        async fn get_receipt(&self, request: Request<v1::ReceiptQuery>) -> Result<Response<v1::ReceiptLookup>, Status> {
            let actor = self.authenticate(&request)?;
            Ok(Response::new(self.daemon.get_receipt(&actor, request.into_inner()).await?))
        }
    }
}

service! {
    TreeService;
    commands {
        spawn(SpawnRequest);
        stop_agent(StopAgentRequest);
        stop_subtree(StopSubtreeRequest);
        stop_all(StopAllRequest);
        resume_agent(ResumeAgentRequest);
        restart_agent(RestartAgentRequest);
        pause_tree(PauseTreeRequest);
        resume_tree(ResumeTreeRequest);
        set_watcher(SetWatcherRequest);
        kill_process(KillProcessRequest);
    }
    lists {
        list_subtree(ListSubtreeRequest) -> ListSubtreeResponse |s, r| [format!("subtree:{}:{}:{}", r.root_id, r.min_depth, r.max_depth)] {
            sorted(mission::descendants(s, &r.root_id)
                .into_iter()
                .filter(|(_, depth)| *depth >= r.min_depth && (r.max_depth == 0 || *depth <= r.max_depth))
                .filter_map(|(id, depth)| {
                    let ordinal = s.internal.agents.get(&id).map(|meta| meta.ordinal).unwrap_or_default();
                    s.get::<v1::Agent>(&id).map(|agent| (format!("{depth:04}/{ordinal:012}/{id}"), agent))
                })
                .collect::<Vec<_>>())
        };
        list_ancestors(ListAncestorsRequest) -> ListAncestorsResponse |s, r| [format!("ancestors:{}", r.agent_id)] {
            let mut rows = Vec::new();
            let mut cursor = s.get::<v1::Agent>(&r.agent_id).and_then(|agent| agent.parent_id.clone());
            let mut depth = 0u32;
            while let Some(parent_id) = cursor {
                let Some(parent) = s.get::<v1::Agent>(&parent_id) else { break };
                depth += 1;
                rows.push((format!("{depth:04}/{parent_id}"), parent));
                cursor = parent.parent_id.clone();
                if depth > 10_000 { break; }
            }
            rows
        };
        list_folded_milestones(ListFoldedMilestonesRequest) -> ListFoldedMilestonesResponse |s, r| [format!("folded:{}", r.root_id)] {
            by::<v1::Milestone>(s, |milestone| r.root_id.is_empty() || milestone.root_agent_id == r.root_id)
        };
        list_watchers(ListWatchersRequest) -> ListWatchersResponse |s, _r| ["watchers".into()] all::<v1::Watcher>(s);
        list_processes(ListProcessesRequest) -> ListProcessesResponse |s, _r| ["processes".into()] all::<v1::OwnedProcess>(s);
        list_recovery_batches(ListRecoveryBatchesRequest) -> ListRecoveryBatchesResponse |s, _r| ["recovery_batches".into()] all::<v1::RecoveryBatch>(s);
    }
    owned {
        list_wave_members(ListWaveMembersRequest) -> ListWaveMembersResponse |s, r, env| [format!("wave_members:{}", r.wave_id)] {
            s.tables.agents.iter()
                .filter(|(_, agent)| agent.wave_id.as_deref() == Some(r.wave_id.as_str()))
                .map(|(id, agent)| {
                    let finished = matches!(crate::state::agent_state(agent), Some(v1::AgentState::Done));
                    (id.clone(), v1::Member {
                        r#ref: Some(v1::Ref { kind: "members".into(), id: format!("{}/{id}", r.wave_id), revision: crate::mission::revision(&agent.r#ref), environment_id: env.clone() }),
                        wave_id: r.wave_id.clone(),
                        agent_id: id.clone(),
                        state: agent.state,
                        finished,
                        result_ref: None,
                    })
                })
                .collect::<Vec<_>>()
        };
        list_watcher_runs(ListWatcherRunsRequest) -> ListWatcherRunsResponse |_s, r, _env| [format!("watcher_runs:{}", r.watcher_id)] empty::<v1::WatcherRun>();
        list_logs(ListLogsRequest) -> ListLogsResponse |_s, r, _env| [format!("logs:{}", r.process_id)] empty::<v1::LogChunk>();
    }
    custom {
        async fn list_recovery_leads(&self, request: Request<v1::ListRecoveryLeadsRequest>) -> Result<Response<v1::ListRecoveryLeadsResponse>, Status> {
            let _actor = self.authenticate(&request)?;
            let request = request.into_inner();
            let cut = self.daemon.cut();
            let prefix = format!("{}/", request.recovery_id);
            let (leads, page_info) = self.daemon.read(|s| {
                let rows: Vec<(String, &v1::RecoveryLeadEntry)> = s
                    .rows::<v1::RecoveryLeadEntry>()
                    .range(prefix.clone()..)
                    .take_while(|(key, _)| key.starts_with(&prefix))
                    .map(|(key, lead)| (key.clone(), lead))
                    .collect();
                paging::page_plain(&cut, request.page.as_ref(), &format!("recovery_leads:{}", request.recovery_id), rows)
            })?;
            Ok(Response::new(v1::ListRecoveryLeadsResponse { leads, page_info: Some(page_info) }))
        }

        async fn resume_all(&self, request: Request<v1::ResumeAllRequest>) -> Result<Response<v1::ResumeAllResponse>, Status> {
            let actor = self.authenticate(&request)?;
            Ok(Response::new(self.daemon.resume_all(&actor, request.into_inner()).await?))
        }

        async fn list_recovery_outcomes(&self, request: Request<v1::ListRecoveryOutcomesRequest>) -> Result<Response<v1::ResumeAllResponse>, Status> {
            let _actor = self.authenticate(&request)?;
            Ok(Response::new(self.daemon.list_recovery_outcomes(request.into_inner()).await?))
        }
    }
}

service! {
    PlanService;
    commands {
        edit_node(EditNodeRequest);
        review_delta(ReviewDeltaRequest);
        run_ready(RunReadyRequest);
        grant_files(GrantFilesRequest);
        release_files(ReleaseFilesRequest);
        publish_contract(PublishContractRequest);
        plan_verify_lane(PlanVerifyLaneRequest);
        review_submit(ReviewSubmitRequest);
        triage_finding(TriageFindingRequest);
        update_finding(UpdateFindingRequest);
        mark_done(MarkDoneRequest);
        land_lane(LandLaneRequest);
        retry_landing(RetryLandingRequest);
        compact_plan(CompactPlanRequest);
    }
    lists {
        list_nodes(ListNodesRequest) -> ListNodesResponse |s, r| [format!("nodes:{}", opt(&window_target(&r.window).mission_id))] {
            let mission = window_target(&r.window).mission_id.unwrap_or_default();
            by::<v1::PlanNode>(s, |node| {
                mission.is_empty() || s.internal.nodes.get(&node.id).is_some_and(|meta| meta.mission_id == mission)
            })
        };
        list_edges(ListEdgesRequest) -> ListEdgesResponse |s, _r| ["edges".into()] all::<v1::Edge>(s);
        list_delta(ListDeltaRequest) -> ListDeltaResponse |s, r| [format!("delta:{}:{}", r.from_structural_revision, r.to_structural_revision)] {
            by::<v1::StructuralChange>(s, |change| {
                change.structural_revision > r.from_structural_revision
                    && (r.to_structural_revision == 0 || change.structural_revision <= r.to_structural_revision)
            })
        };
        list_findings(ListFindingsRequest) -> ListFindingsResponse |s, r| [format!("findings:{}", opt(&window_target(&r.window).node_id))] {
            let lane = window_target(&r.window).node_id.unwrap_or_default();
            by::<v1::Finding>(s, |finding| lane.is_empty() || finding.lane_id == lane)
        };
        list_milestones(ListMilestonesRequest) -> ListMilestonesResponse |s, _r| ["milestones".into()] all::<v1::MilestoneSummary>(s);
        list_file_locks(ListFileLocksRequest) -> ListFileLocksResponse |s, r| [format!("file_locks:{}", r.repo_id)] {
            by::<v1::FileLock>(s, |lock| r.repo_id.is_empty() || lock.repo_id == r.repo_id)
        };
        list_landing_stages(ListLandingStagesRequest) -> ListLandingStagesResponse |s, r| [format!("landing:{}", r.lane_id)] {
            by::<v1::LandingStage>(s, |stage| r.lane_id.is_empty() || stage.lane_id == r.lane_id)
        };
    }
    owned {
        list_contracts(ListContractsRequest) -> ListContractsResponse |_s, _r, _env| ["contracts".into()] empty::<v1::Contract>();
    }
    custom {
        async fn list_milestone_range(&self, request: Request<v1::ListMilestoneRangeRequest>) -> Result<Response<v1::ListMilestoneRangeResponse>, Status> {
            let _actor = self.authenticate(&request)?;
            let request = request.into_inner();
            let cut = self.daemon.cut();
            let milestone = request.milestone_id.clone();
            let (from, to) = (request.from_ordinal, request.to_ordinal);
            let archived = self
                .daemon
                .query_ledger(move |conn| plan_engine::read_milestone_range(conn, &milestone, from, to))
                .await?;
            let rows: Vec<(String, &v1::ArchivedNode)> = archived
                .iter()
                .map(|node| (format!("{:012}", node.range_ordinal), node))
                .collect();
            let scope = format!("milestone_range:{}:{}:{}", request.milestone_id, from, to);
            let (rows, page) = paging::page(&cut, request.window.as_ref(), &scope, rows)?;
            Ok(Response::new(v1::ListMilestoneRangeResponse { rows, page: Some(page), at: Some(cut.cursor()) }))
        }

        async fn get_lane_gate(&self, request: Request<v1::Target>) -> Result<Response<v1::LaneGate>, Status> {
            let _actor = self.authenticate(&request)?;
            let target = request.into_inner();
            if target.environment_id != self.daemon.environment_id() {
                return Err(Status::not_found("environment is not served by this host"));
            }
            let env = self.daemon.environment_id().to_owned();
            self.daemon
                .read(|s| plan_engine::lane_gate(s, &env, &target))
                .map(Response::new)
                .ok_or_else(|| Status::not_found("lane"))
        }
    }
}

service! {
    PrService;
    commands {
        link_pr(LinkPrRequest);
        unlink_pr(UnlinkPrRequest);
        watch_pr(WatchPrRequest);
        generate_guide(GenerateGuideRequest);
        reply(ReplyRequest);
        resolve_thread(ResolveThreadRequest);
        approve_pr(ApprovePrRequest);
        withdraw_merge(WithdrawMergeRequest);
    }
    lists {
        list_prs(ListPrsRequest) -> ListPrsResponse |s, _r| ["prs".into()] all::<v1::PullRequest>(s);
        list_pr_checks(ListPrChecksRequest) -> ListPrChecksResponse |s, r| [format!("pr_checks:{}", r.pr_id)] {
            by::<v1::PrCheck>(s, |check| r.pr_id.is_empty() || check.pr_id == r.pr_id)
        };
        list_threads(ListThreadsRequest) -> ListThreadsResponse |s, r| [format!("threads:{}", r.pr_id)] {
            by::<v1::ReviewThread>(s, |thread| r.pr_id.is_empty() || thread.pr_id == r.pr_id)
        };
    }
    owned {
        list_review_guide(ListReviewGuideRequest) -> ListReviewGuideResponse |_s, r, _env| [format!("guide:{}", r.pr_id)] empty::<v1::GuideEntry>();
        list_changes(ListChangesRequest) -> ListChangesResponse |_s, r, _env| [format!("changes:{}", r.pr_id)] empty::<v1::ChangedFile>();
        list_hunks(ListHunksRequest) -> ListHunksResponse |_s, r, _env| [format!("hunks:{}", r.file_id)] empty::<v1::Hunk>();
    }
    custom {}
}

service! {
    RoutingService;
    commands {
        register_harness(RegisterHarnessRequest);
        discover_models(DiscoverModelsRequest);
        connect_account(ConnectAccountRequest);
        set_fallback_policy(SetFallbackPolicyRequest);
        failback(FailbackRequest);
        update_role(UpdateRoleRequest);
        set_mcp_server(SetMcpServerRequest);
        set_account_status(SetAccountStatusRequest);
        set_agent_route(SetAgentRouteRequest);
    }
    lists {
        list_harnesses(ListHarnessesRequest) -> ListHarnessesResponse |s, _r| ["harnesses".into()] {
            sorted(s.rows::<v1::Harness>().iter()
                .map(|(key, harness)| {
                    let rank = harness.connection.unwrap_or(i32::MAX);
                    (format!("{rank:010}/{}/{key}", harness.label.to_lowercase()), harness)
                })
                .collect())
        };
        list_models(ListModelsRequest) -> ListModelsResponse |s, r| [format!("models:{}", opt(&r.harness_key))] {
            by::<v1::Model>(s, |model| r.harness_key.as_ref().is_none_or(|key| &model.harness_key == key))
        };
        list_pools(ListPoolsRequest) -> ListPoolsResponse |s, r| [format!("pools:{}", opt(&r.harness_key))] {
            by::<v1::Pool>(s, |pool| r.harness_key.as_ref().is_none_or(|key| &pool.harness_key == key))
        };
        list_accounts(ListAccountsRequest) -> ListAccountsResponse |s, r| [format!("accounts:{}:{}", opt(&r.harness_key), opt(&r.pool_key))] {
            s.rows::<v1::Account>().iter()
                .filter(|(_, account)| r.harness_key.as_ref().is_none_or(|key| &account.harness_key == key))
                .filter(|(key, _)| r.pool_key.as_ref().is_none_or(|pool| s.internal.accounts.get(*key).is_some_and(|meta| &meta.pool_key == pool)))
                .map(|(key, account)| (key.clone(), account))
                .collect::<Vec<_>>()
        };
        list_pins(ListPinsRequest) -> ListPinsResponse |s, r| [format!("pins:{}:{}", opt(&r.account_key), opt(&r.agent_id))] {
            by::<v1::Pin>(s, |pin| {
                r.agent_id.as_ref().is_none_or(|agent| &pin.agent_id == agent)
                    && r.account_key.as_ref().is_none_or(|account| &pin.account_key == account)
            })
        };
        list_quotas(ListQuotasRequest) -> ListQuotasResponse |s, r| [format!("quotas:{}", r.account_key)] {
            by::<v1::QuotaWindow>(s, |quota| r.account_key.is_empty() || quota.account_key == r.account_key)
        };
        list_usage(ListUsageRequest) -> ListUsageResponse |s, r| [format!("usage:{}", opt(&r.account_key))] {
            by::<v1::UsageSample>(s, |sample| r.account_key.as_ref().is_none_or(|key| &sample.account_key == key))
        };
        list_policies(ListPoliciesRequest) -> ListPoliciesResponse |s, _r| ["policies".into()] all::<v1::FallbackPolicy>(s);
        list_fallback_entries(ListFallbackEntriesRequest) -> ListFallbackEntriesResponse |s, r| [format!("fallback_entries:{}", r.chain_id)] {
            let prefix = format!("{}/", r.chain_id);
            s.rows::<v1::FallbackEntry>()
                .range(prefix.clone()..)
                .take_while(|(key, _)| key.starts_with(&prefix))
                .map(|(key, entry)| (key.clone(), entry))
                .collect::<Vec<_>>()
        };
        list_route_history(ListRouteHistoryRequest) -> ListRouteHistoryResponse |s, r| [format!("route_history:{}", opt(&r.agent_id))] {
            by::<v1::RouteEvent>(s, |event| r.agent_id.as_ref().is_none_or(|agent| &event.agent_id == agent))
        };
        list_roles(ListRolesRequest) -> ListRolesResponse |s, _r| ["roles".into()] all::<v1::Role>(s);
        list_mcp_servers(ListMcpServersRequest) -> ListMcpServersResponse |s, _r| ["mcp_servers".into()] all::<v1::McpServer>(s);
    }
    owned {
        list_capabilities(ListCapabilitiesRequest) -> ListCapabilitiesResponse |s, r, _env| [format!("capabilities:{}:{}", r.harness_key, opt(&r.model_key))] {
            crate::harness::effective_capabilities(s, &r.harness_key, opt(&r.model_key))
                .into_iter()
                .map(|capability| (capability.key.clone(), capability))
                .collect::<Vec<_>>()
        };
    }
    custom {}
}

service! {
    EnvironmentService;
    commands {
        begin_pairing(BeginPairingRequest);
        pair_device(PairDeviceRequest);
        revoke_device(RevokeDeviceRequest);
        link_environment(LinkEnvironmentRequest);
        unlink_environment(UnlinkEnvironmentRequest);
        dispatch_branch(DispatchBranchRequest);
        handoff_mission(HandoffMissionRequest);
        prepare_transfer(PrepareTransferRequest);
        deliver_peer_message(DeliverPeerMessageRequest);
        acquire_lease(AcquireLeaseRequest);
        release_lease(ReleaseLeaseRequest);
        cancel_wait(CancelWaitRequest);
        force_release(ForceReleaseRequest);
    }
    lists {
        list_environments(ListEnvironmentsRequest) -> ListEnvironmentsResponse |s, _r| ["environments".into()] all::<v1::Environment>(s);
        list_routes(ListRoutesRequest) -> ListRoutesResponse |s, _r| ["routes".into()] all::<v1::ConnectionRoute>(s);
        list_devices(ListDevicesRequest) -> ListDevicesResponse |s, _r| ["devices".into()] all::<v1::Device>(s);
        list_leases(ListLeasesRequest) -> ListLeasesResponse |s, r| [format!("leases:{}", opt(&r.resource_key))] {
            by::<v1::Lease>(s, |lease| r.resource_key.as_ref().is_none_or(|key| &lease.resource_key == key))
        };
        list_waiters(ListWaitersRequest) -> ListWaitersResponse |s, r| [format!("waiters:{}", opt(&r.resource_key))] {
            sorted(s.rows::<v1::Waiter>().values()
                .filter(|waiter| r.resource_key.as_ref().is_none_or(|key| &waiter.resource_key == key))
                .map(|waiter| (format!("{}/{:012}", waiter.resource_key, waiter.position), waiter))
                .collect())
        };
        list_host_receipts(ListHostReceiptsRequest) -> ListHostReceiptsResponse |s, r| [format!("host_receipts:{}", opt(&r.origin_environment_id))] {
            by::<v1::HostReceipt>(s, |receipt| r.origin_environment_id.as_ref().is_none_or(|origin| &receipt.origin_environment_id == origin))
        };
        list_handoffs(ListHandoffsRequest) -> ListHandoffsResponse |s, _r| ["handoffs".into()] all::<v1::Handoff>(s);
    }
    owned {}
    custom {}
}

#[tonic::async_trait]
impl SearchService for AkortService {
    async fn search(
        &self,
        request: Request<v1::SearchRequest>,
    ) -> Result<Response<v1::SearchResponse>, Status> {
        let _actor = self.authenticate(&request)?;
        let request = request.into_inner();
        let kinds = request
            .kinds
            .iter()
            .map(|raw| {
                v1::SearchKind::try_from(*raw)
                    .map_err(|_| Status::invalid_argument("unknown search kind"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let cut = self.daemon.cut();
        let env = cut.env.clone();
        let (rows, page) = self.daemon.read(|s| {
            let hits = mission::search(s, &env, &request.query, &kinds);
            let rows = hits.iter().map(|(key, hit)| (key.clone(), hit)).collect();
            paging::page(
                &cut,
                request.window.as_ref(),
                &format!("search:{}:{:?}", request.query, request.kinds),
                rows,
            )
        })?;
        Ok(Response::new(v1::SearchResponse {
            rows,
            page: Some(page),
            at: Some(cut.cursor()),
        }))
    }
}

#[tonic::async_trait]
impl EventStreamService for AkortService {
    type SyncEventsStream = stream::Outbound;

    async fn sync_events(
        &self,
        request: Request<tonic::Streaming<v1::ClientFrame>>,
    ) -> Result<Response<Self::SyncEventsStream>, Status> {
        let actor = self.authenticate(&request)?;
        let mut response = Response::new(stream::sync_events(
            self.daemon.clone(),
            actor,
            request.into_inner(),
        ));
        let metadata = response.metadata_mut();
        if let Ok(value) = self.daemon.environment_id().parse() {
            metadata.insert("x-akort-environment", value);
        }
        if let Ok(value) = self.daemon.stream_epoch().parse() {
            metadata.insert("x-akort-stream-epoch", value);
        }
        Ok(response)
    }
}

impl AkortDaemon {
    /// `TreeService.ResumeAll`: durable attempt keyed by `(recovery_id, idempotency_key)`; returns the
    /// first page of its immutable outcomes.
    pub async fn resume_all(
        &self,
        actor: &Actor,
        request: v1::ResumeAllRequest,
    ) -> Result<v1::ResumeAllResponse, Status> {
        if self.is_device_revoked(&actor.device) {
            return Err(Status::permission_denied("device revoked"));
        }
        let principal = actor.principal.clone();
        let req = request.clone();
        let outcomes = self
            .host(move |tx| scheduler::resume_all(tx, &principal, &req))
            .await?
            .map_err(|rejection| {
                let code = rejection.code().unwrap_or(v1::IssueCode::InvalidArgument);
                match code {
                    v1::IssueCode::NotFound => Status::not_found("recovery batch"),
                    v1::IssueCode::IdempotencyConflict => {
                        Status::already_exists("idempotency_key was used for a different selection")
                    }
                    _ => Status::invalid_argument(code.as_str_name()),
                }
            })?;
        drop(outcomes);
        self.list_recovery_outcomes(v1::ListRecoveryOutcomesRequest {
            recovery_id: request.recovery_id,
            idempotency_key: request.idempotency_key,
            page: None,
        })
        .await
    }

    pub async fn list_recovery_outcomes(
        &self,
        request: v1::ListRecoveryOutcomesRequest,
    ) -> Result<v1::ResumeAllResponse, Status> {
        let recovery_id = request.recovery_id.clone();
        let key = request.idempotency_key.clone();
        let (outcomes, remaining) = self
            .query_ledger(move |conn| {
                let remaining = scheduler::load_attempt_remaining(conn, &recovery_id, &key)?;
                let outcomes = scheduler::load_outcomes(conn, &recovery_id, &key)?;
                Ok((outcomes, remaining))
            })
            .await?;
        let remaining = remaining.ok_or_else(|| Status::not_found("recovery attempt"))?;
        let cut = self.cut();
        let rows: Vec<(String, &v1::RecoveryLeadOutcome)> = outcomes
            .iter()
            .enumerate()
            .map(|(ordinal, outcome)| (format!("{ordinal:012}"), outcome))
            .collect();
        let scope = format!(
            "recovery_outcomes:{}:{}",
            request.recovery_id, request.idempotency_key
        );
        let (outcomes, page_info) = paging::page_plain(&cut, request.page.as_ref(), &scope, rows)?;
        Ok(v1::ResumeAllResponse {
            recovery_id: request.recovery_id,
            outcomes,
            page_info: Some(page_info),
            remaining_unresolved: remaining,
        })
    }
}

pub async fn serve(
    listener: tokio::net::TcpListener,
    daemon: Arc<AkortDaemon>,
) -> Result<(), crate::DaemonError> {
    serve_with_shutdown(listener, daemon, std::future::pending()).await
}

pub async fn serve_with_shutdown(
    listener: tokio::net::TcpListener,
    daemon: Arc<AkortDaemon>,
    shutdown: impl std::future::Future<Output = ()> + Send,
) -> Result<(), crate::DaemonError> {
    daemon.check_plaintext_listener(listener.local_addr()?)?;
    let scoped_worker = daemon.try_spawn_configured_outbox_worker();
    let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
    let served = crate::router(daemon)
        .serve_with_incoming_shutdown(incoming, shutdown)
        .await;
    if let Some((stop_tx, handle)) = scoped_worker {
        stop_tx.send_replace(true);
        let _ = handle.await;
    }
    served?;
    Ok(())
}
