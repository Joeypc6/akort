use prost::Message;

use crate::client::{AkortClient, Rpc};
use crate::v1;

macro_rules! define_commands {
    (
        meta { $( $variant:ident ( $req:ident ) => $method:ident , )* }
        keyed { $( $kvariant:ident ( $kreq:ident ) => $kmethod:ident , )* }
    ) => {
        /// Every receipt-returning write, wrapping its generated request unchanged.
        #[derive(Debug, Clone, PartialEq)]
        #[allow(clippy::large_enum_variant)]
        pub enum Command {
            $( $variant(v1::$req), )*
            $( $kvariant(v1::$kreq), )*
        }

        impl Command {
            /// The generated snake_case RPC name.
            pub fn method(&self) -> &'static str {
                match self {
                    $( Self::$variant(_) => stringify!($method), )*
                    $( Self::$kvariant(_) => stringify!($kmethod), )*
                }
            }

            /// The full gRPC path a `ForwardedCommandEnvelope.method` must carry for this command.
            pub fn grpc_path(&self) -> String {
                crate::client::grpc_path(self.method())
                    .expect("every command is a generated unary RPC")
            }

            /// `CommandMeta` for envelope commands; `None` for explicit recovery envelopes keyed by `idempotency_key`.
            pub fn meta(&self) -> Option<&v1::CommandMeta> {
                match self {
                    $( Self::$variant(request) => request.meta.as_ref(), )*
                    $( Self::$kvariant(_) => None, )*
                }
            }

            pub fn meta_mut(&mut self) -> Option<&mut v1::CommandMeta> {
                match self {
                    $( Self::$variant(request) => Some(request.meta.get_or_insert_with(Default::default)), )*
                    $( Self::$kvariant(_) => None, )*
                }
            }

            fn key_mut(&mut self) -> Option<&mut String> {
                match self {
                    $( Self::$variant(_) => None, )*
                    $( Self::$kvariant(request) => Some(&mut request.idempotency_key), )*
                }
            }

            pub fn encode(&self) -> Vec<u8> {
                match self {
                    $( Self::$variant(request) => request.encode_to_vec(), )*
                    $( Self::$kvariant(request) => request.encode_to_vec(), )*
                }
            }

            pub fn decode(method: &str, bytes: &[u8]) -> Option<Self> {
                match method {
                    $( stringify!($method) => v1::$req::decode(bytes).ok().map(Self::$variant), )*
                    $( stringify!($kmethod) => v1::$kreq::decode(bytes).ok().map(Self::$kvariant), )*
                    _ => None,
                }
            }

            pub fn dispatch(self, client: &dyn AkortClient) -> Rpc<v1::Receipt> {
                match self {
                    $( Self::$variant(request) => client.$method(request), )*
                    $( Self::$kvariant(request) => client.$kmethod(request), )*
                }
            }
        }
    };
}

define_commands! {
    meta {
        StageBatch(StageBatchRequest) => stage_batch,
        CreateProject(CreateProjectRequest) => create_project,
        PreviewImport(PreviewImportRequest) => preview_import,
        StageImport(StageImportRequest) => stage_import,
        CommitImport(CommitImportRequest) => commit_import,
        CancelImport(CancelImportRequest) => cancel_import,
        RemoveImport(RemoveImportRequest) => remove_import,
        CreateMission(CreateMissionRequest) => create_mission,
        ArchiveMission(ArchiveMissionRequest) => archive_mission,
        Send(SendRequest) => send,
        Queue(QueueRequest) => queue,
        EditQueue(EditQueueRequest) => edit_queue,
        Steer(SteerRequest) => steer,
        AnswerRequest(AnswerRequestRequest) => answer_request,
        UpdateStage(UpdateStageRequest) => update_stage,
        UpdateTodo(UpdateTodoRequest) => update_todo,
        AskParent(AskParentRequest) => ask_parent,
        Escalate(EscalateRequest) => escalate,
        SetPermissions(SetPermissionsRequest) => set_permissions,
        Spawn(SpawnRequest) => spawn,
        StopAgent(StopAgentRequest) => stop_agent,
        StopSubtree(StopSubtreeRequest) => stop_subtree,
        StopAll(StopAllRequest) => stop_all,
        ResumeAgent(ResumeAgentRequest) => resume_agent,
        RestartAgent(RestartAgentRequest) => restart_agent,
        PauseTree(PauseTreeRequest) => pause_tree,
        ResumeTree(ResumeTreeRequest) => resume_tree,
        SetWatcher(SetWatcherRequest) => set_watcher,
        KillProcess(KillProcessRequest) => kill_process,
        EditNode(EditNodeRequest) => edit_node,
        ReviewDelta(ReviewDeltaRequest) => review_delta,
        RunReady(RunReadyRequest) => run_ready,
        GrantFiles(GrantFilesRequest) => grant_files,
        ReleaseFiles(ReleaseFilesRequest) => release_files,
        PublishContract(PublishContractRequest) => publish_contract,
        PlanVerifyLane(PlanVerifyLaneRequest) => plan_verify_lane,
        ReviewSubmit(ReviewSubmitRequest) => review_submit,
        TriageFinding(TriageFindingRequest) => triage_finding,
        UpdateFinding(UpdateFindingRequest) => update_finding,
        MarkDone(MarkDoneRequest) => mark_done,
        LandLane(LandLaneRequest) => land_lane,
        RetryLanding(RetryLandingRequest) => retry_landing,
        CompactPlan(CompactPlanRequest) => compact_plan,
        LinkPr(LinkPrRequest) => link_pr,
        UnlinkPr(UnlinkPrRequest) => unlink_pr,
        WatchPr(WatchPrRequest) => watch_pr,
        GenerateGuide(GenerateGuideRequest) => generate_guide,
        Reply(ReplyRequest) => reply,
        ResolveThread(ResolveThreadRequest) => resolve_thread,
        ApprovePr(ApprovePrRequest) => approve_pr,
        WithdrawMerge(WithdrawMergeRequest) => withdraw_merge,
        RegisterHarness(RegisterHarnessRequest) => register_harness,
        DiscoverModels(DiscoverModelsRequest) => discover_models,
        ConnectAccount(ConnectAccountRequest) => connect_account,
        SetFallbackPolicy(SetFallbackPolicyRequest) => set_fallback_policy,
        Failback(FailbackRequest) => failback,
        UpdateRole(UpdateRoleRequest) => update_role,
        SetMcpServer(SetMcpServerRequest) => set_mcp_server,
        SetAgentRoute(SetAgentRouteRequest) => set_agent_route,
        BeginPairing(BeginPairingRequest) => begin_pairing,
        PairDevice(PairDeviceRequest) => pair_device,
        RevokeDevice(RevokeDeviceRequest) => revoke_device,
        LinkEnvironment(LinkEnvironmentRequest) => link_environment,
        UnlinkEnvironment(UnlinkEnvironmentRequest) => unlink_environment,
        DispatchBranch(DispatchBranchRequest) => dispatch_branch,
        HandoffMission(HandoffMissionRequest) => handoff_mission,
        PrepareTransfer(PrepareTransferRequest) => prepare_transfer,
        DeliverPeerMessage(DeliverPeerMessageRequest) => deliver_peer_message,
        AcquireLease(AcquireLeaseRequest) => acquire_lease,
        ReleaseLease(ReleaseLeaseRequest) => release_lease,
        CancelWait(CancelWaitRequest) => cancel_wait,
        ForceRelease(ForceReleaseRequest) => force_release,
    }
    keyed {
        SetAccountStatus(SetAccountStatusRequest) => set_account_status,
    }
}

impl Command {
    /// The request identity: `meta.client_request_id`, or `idempotency_key` for keyed envelopes.
    pub fn client_request_id(&self) -> &str {
        match self {
            Self::SetAccountStatus(request) => &request.idempotency_key,
            other => other
                .meta()
                .map_or("", |meta| meta.client_request_id.as_str()),
        }
    }

    /// Allocates a UUIDv7 identity when absent and binds environment and device.
    pub fn bind(&mut self, environment_id: &str, device_id: &str) -> String {
        if let Some(key) = self.key_mut() {
            if key.is_empty() {
                *key = akort_proto::new_request_id();
            }
            return key.clone();
        }
        let meta = self
            .meta_mut()
            .expect("envelope commands carry CommandMeta");
        if meta.client_request_id.is_empty() {
            meta.client_request_id = akort_proto::new_request_id();
        }
        if meta.device_id.is_empty() {
            meta.device_id = device_id.to_owned();
        }
        let target = meta.target.get_or_insert_with(Default::default);
        if target.environment_id.is_empty() {
            target.environment_id = environment_id.to_owned();
        }
        meta.client_request_id.clone()
    }

    /// Whether explicit receipt absence permits resending the identical intent under the same ID.
    pub fn resend_eligible(&self) -> bool {
        matches!(
            self,
            Self::StageBatch(_)
                | Self::Queue(_)
                | Self::EditQueue(_)
                | Self::UpdateTodo(_)
                | Self::TriageFinding(_)
                | Self::UpdateFinding(_)
                | Self::Reply(_)
                | Self::ResolveThread(_)
                | Self::WatchPr(_)
                | Self::ArchiveMission(_)
        )
    }
}
