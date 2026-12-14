use std::collections::BTreeSet;

use akort_proto::v1;
use prost::Message;
use rusqlite::{OptionalExtension, params};
use sha2::Digest;
use subtle::ConstantTimeEq;
use tonic::Status;

use crate::daemon::Actor;
use crate::error::DaemonError;
use crate::plan_engine::{MAX_COMPACT_SELECTION, decode_run_selection_bytes};
use crate::staging::{STAGED_BATCH_KIND, digest as staged_digest, target_key};
use crate::state::{DaemonState, ref_id};

pub const AGENT_TOKEN_PREFIX: &str = "akort-agent:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActorKind {
    Owner,
    Device,
    Agent {
        token_id: String,
        agent_id: String,
        role_key: String,
        mission_id: String,
        owner_epoch: u64,
        pin_generation: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalRole {
    Root,
    Lead,
    Implementer,
    HighReasoningImplementer,
    Fanout,
    Researcher,
    Reviewer,
    SpecReviewer,
    Tester,
    Watcher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltInTool {
    StageUpdate,
    TodoUpdate,
    AskParent,
    Escalate,
    Delegate,
    WaveManage,
    AgentControl,
    SubtreeRead,
    WatcherSet,
    WatcherNotify,
    PlanRead,
    PlanEdit,
    PlanCompact,
    FileGrant,
    ContractRead,
    ContractPublish,
    LeaseManage,
    LaneVerify,
    ReviewSubmit,
    FindingTriage,
    FindingUpdate,
    LaneComplete,
    PrManage,
}

impl BuiltInTool {
    pub const fn name(self) -> &'static str {
        match self {
            Self::StageUpdate => "stage_update",
            Self::TodoUpdate => "todo_update",
            Self::AskParent => "ask_parent",
            Self::Escalate => "escalate",
            Self::Delegate => "delegate",
            Self::WaveManage => "wave_manage",
            Self::AgentControl => "agent_control",
            Self::SubtreeRead => "subtree_read",
            Self::WatcherSet => "watcher_set",
            Self::WatcherNotify => "watcher_notify",
            Self::PlanRead => "plan_read",
            Self::PlanEdit => "plan_edit",
            Self::PlanCompact => "plan_compact",
            Self::FileGrant => "file_grant",
            Self::ContractRead => "contract_read",
            Self::ContractPublish => "contract_publish",
            Self::LeaseManage => "lease_manage",
            Self::LaneVerify => "lane_verify",
            Self::ReviewSubmit => "review_submit",
            Self::FindingTriage => "finding_triage",
            Self::FindingUpdate => "finding_update",
            Self::LaneComplete => "lane_complete",
            Self::PrManage => "pr_manage",
        }
    }
}

const ROOT_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::TodoUpdate,
    BuiltInTool::Escalate,
    BuiltInTool::Delegate,
    BuiltInTool::WaveManage,
    BuiltInTool::AgentControl,
    BuiltInTool::SubtreeRead,
    BuiltInTool::WatcherSet,
    BuiltInTool::PlanRead,
    BuiltInTool::PlanEdit,
    BuiltInTool::PlanCompact,
    BuiltInTool::FileGrant,
    BuiltInTool::ContractRead,
    BuiltInTool::ContractPublish,
    BuiltInTool::LeaseManage,
    BuiltInTool::LaneVerify,
    BuiltInTool::FindingTriage,
    BuiltInTool::FindingUpdate,
    BuiltInTool::LaneComplete,
    BuiltInTool::PrManage,
];

const LEAD_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::TodoUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::Escalate,
    BuiltInTool::Delegate,
    BuiltInTool::WaveManage,
    BuiltInTool::AgentControl,
    BuiltInTool::SubtreeRead,
    BuiltInTool::PlanRead,
    BuiltInTool::PlanEdit,
    BuiltInTool::FileGrant,
    BuiltInTool::ContractRead,
    BuiltInTool::ContractPublish,
    BuiltInTool::LeaseManage,
    BuiltInTool::LaneVerify,
    BuiltInTool::FindingTriage,
    BuiltInTool::FindingUpdate,
    BuiltInTool::LaneComplete,
    BuiltInTool::PrManage,
];

const IMPLEMENTER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::TodoUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::LeaseManage,
    BuiltInTool::LaneVerify,
    BuiltInTool::FindingUpdate,
];

const HIGH_REASONING_IMPLEMENTER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::TodoUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::ContractPublish,
    BuiltInTool::LeaseManage,
    BuiltInTool::LaneVerify,
    BuiltInTool::FindingUpdate,
];

const FANOUT_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::Delegate,
    BuiltInTool::WaveManage,
    BuiltInTool::AgentControl,
    BuiltInTool::SubtreeRead,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::LeaseManage,
    BuiltInTool::LaneVerify,
];

const RESEARCHER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::SubtreeRead,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::PrManage,
];

const REVIEWER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::SubtreeRead,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::LaneVerify,
    BuiltInTool::ReviewSubmit,
    BuiltInTool::FindingUpdate,
    BuiltInTool::PrManage,
];

const SPEC_REVIEWER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::SubtreeRead,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::ReviewSubmit,
    BuiltInTool::FindingUpdate,
];

const TESTER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::StageUpdate,
    BuiltInTool::TodoUpdate,
    BuiltInTool::AskParent,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::LeaseManage,
    BuiltInTool::LaneVerify,
    BuiltInTool::FindingUpdate,
    BuiltInTool::PrManage,
];

const WATCHER_TOOLS: &[BuiltInTool] = &[
    BuiltInTool::AskParent,
    BuiltInTool::Escalate,
    BuiltInTool::SubtreeRead,
    BuiltInTool::WatcherNotify,
    BuiltInTool::PlanRead,
    BuiltInTool::ContractRead,
    BuiltInTool::PrManage,
];

impl CanonicalRole {
    pub const ALL: [Self; 10] = [
        Self::Root,
        Self::Lead,
        Self::Implementer,
        Self::HighReasoningImplementer,
        Self::Fanout,
        Self::Researcher,
        Self::Reviewer,
        Self::SpecReviewer,
        Self::Tester,
        Self::Watcher,
    ];

    pub fn parse(role_key: &str) -> Option<Self> {
        match role_key {
            "root" | "coordinator" => Some(Self::Root),
            "lead" => Some(Self::Lead),
            "implementer" | "worker" => Some(Self::Implementer),
            "high_reasoning_implementer" => Some(Self::HighReasoningImplementer),
            "fanout" => Some(Self::Fanout),
            "researcher" => Some(Self::Researcher),
            "reviewer" => Some(Self::Reviewer),
            "spec_reviewer" => Some(Self::SpecReviewer),
            "tester" => Some(Self::Tester),
            "watcher" => Some(Self::Watcher),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Lead => "lead",
            Self::Implementer => "implementer",
            Self::HighReasoningImplementer => "high_reasoning_implementer",
            Self::Fanout => "fanout",
            Self::Researcher => "researcher",
            Self::Reviewer => "reviewer",
            Self::SpecReviewer => "spec_reviewer",
            Self::Tester => "tester",
            Self::Watcher => "watcher",
        }
    }

    pub const fn allowed_tools(self) -> &'static [BuiltInTool] {
        match self {
            Self::Root => ROOT_TOOLS,
            Self::Lead => LEAD_TOOLS,
            Self::Implementer => IMPLEMENTER_TOOLS,
            Self::HighReasoningImplementer => HIGH_REASONING_IMPLEMENTER_TOOLS,
            Self::Fanout => FANOUT_TOOLS,
            Self::Researcher => RESEARCHER_TOOLS,
            Self::Reviewer => REVIEWER_TOOLS,
            Self::SpecReviewer => SPEC_REVIEWER_TOOLS,
            Self::Tester => TESTER_TOOLS,
            Self::Watcher => WATCHER_TOOLS,
        }
    }

    pub fn has_tool(self, tool: BuiltInTool) -> bool {
        self.allowed_tools().contains(&tool)
    }

    pub const fn is_leaf_worker(self) -> bool {
        matches!(
            self,
            Self::Implementer
                | Self::HighReasoningImplementer
                | Self::Researcher
                | Self::Reviewer
                | Self::SpecReviewer
                | Self::Tester
        )
    }
}

pub fn agent_device_id(agent_id: &str) -> String {
    format!("agent:{agent_id}")
}

pub fn token_digest_hex(bearer_token: &str) -> String {
    hex::encode(sha2::Sha256::digest(bearer_token.as_bytes()))
}

pub fn constant_time_str_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub fn parse_agent_bearer(token: &str) -> Option<(&str, &str)> {
    let rest = token.strip_prefix(AGENT_TOKEN_PREFIX)?;
    let (token_id, mac_hex) = rest.split_once(':')?;
    if token_id.is_empty()
        || mac_hex.is_empty()
        || mac_hex.contains(':')
        || !mac_hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    Some((token_id, mac_hex))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadScope {
    OwnerOnly,
    HostAdmin,
    Plan {
        mission_id: Option<String>,
        node_id: Option<String>,
    },
    Contracts {
        mission_id: Option<String>,
    },
    Subtree {
        root_id: String,
    },
    Ancestors {
        agent_id: String,
    },
    Waves {
        parent_id: Option<String>,
        wave_id: Option<String>,
    },
    Thread {
        thread_id: Option<String>,
    },
    AgentScoped {
        target_agent_id: Option<String>,
    },
    Artifacts {
        artifact_id: Option<String>,
        mission_id: Option<String>,
    },
    PullRequests {
        pr_id: Option<String>,
    },
    Leases {
        resource_key: Option<String>,
    },
    Watchers {
        watcher_id: Option<String>,
    },
    Search {
        mission_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandAction {
    StageBatch,
    UpdateStage {
        check_id: String,
        waive: bool,
        evidence_ref: Option<v1::Ref>,
    },
    UpdateTodo {
        todo_id: String,
    },
    AskParent {
        context_ref: Option<v1::Ref>,
    },
    Escalate,
    Spawn {
        parent_id: String,
        child_role_key: String,
        wave_id: Option<String>,
    },
    OpenWave {
        parent_id: String,
    },
    SealWave {
        wave_id: String,
    },
    AgentControl {
        queue_item_id: Option<String>,
        allow_thread_fallback: bool,
    },
    StopSubtree {
        scope_ref: Option<v1::Ref>,
    },
    StopAll {
        scope_ref: Option<v1::Ref>,
    },
    RootTreeControl,
    SetWatcher {
        rule_ref: Option<v1::Ref>,
        action: Option<i32>,
    },
    NotifyWatcherParent {
        watcher_id: String,
    },
    PlanEdit {
        patch_ref: Option<v1::Ref>,
    },
    RunReady {
        selection_ref: Option<v1::Ref>,
    },
    ReviewDelta,
    PlanCompact {
        selection: Vec<v1::NodeRevisionPrecondition>,
        selection_ref: Option<v1::Ref>,
    },
    GrantFiles,
    ReleaseFiles {
        grant_id: Option<String>,
    },
    PublishContract {
        signature_ref: Option<v1::Ref>,
    },
    LeaseAcquire {
        holder_id: String,
    },
    LeaseRelease {
        lease_id: String,
    },
    LeaseCancelWait {
        waiter_id: String,
    },
    PlanVerifyLane,
    ReviewSubmit {
        verdict: Option<v1::ReviewVerdict>,
    },
    TriageFinding {
        disposition: Option<i32>,
        assignee: Option<String>,
        prerequisite: Option<v1::Ref>,
    },
    UpdateFinding {
        evidence_ref: Option<v1::Ref>,
    },
    LaneComplete,
    RetryLanding {
        stage_receipt: Option<v1::Ref>,
    },
    PrMutate {
        pr_id: Option<String>,
        thread_id: Option<String>,
    },
    OwnerOnly(&'static str),
    OwnerOrDeviceOnly(&'static str),
}

pub fn canonical_agent_mission<'a>(state: &'a DaemonState, agent_id: &str) -> Option<&'a str> {
    state
        .internal
        .agents
        .get(agent_id)
        .map(|meta| meta.mission_id.as_str())
        .filter(|mission| !mission.is_empty())
}

pub fn canonical_node_mission<'a>(state: &'a DaemonState, node_id: &str) -> Option<&'a str> {
    state
        .internal
        .nodes
        .get(node_id)
        .map(|meta| meta.mission_id.as_str())
        .filter(|mission| !mission.is_empty())
}

pub fn canonical_thread_agent<'a>(state: &'a DaemonState, thread_id: &str) -> Option<&'a str> {
    state
        .tables
        .agents
        .iter()
        .find(|(_, agent)| agent.thread_id == thread_id)
        .map(|(id, _)| id.as_str())
}

pub fn is_same_or_descendant(state: &DaemonState, ancestor_id: &str, candidate_id: &str) -> bool {
    if ancestor_id.is_empty() || candidate_id.is_empty() {
        return false;
    }
    let mut cursor = Some(candidate_id);
    for _ in 0..10_000 {
        let Some(current) = cursor else {
            return false;
        };
        if current == ancestor_id {
            return true;
        }
        cursor = state
            .tables
            .agents
            .get(current)
            .and_then(|agent| agent.parent_id.as_deref());
    }
    false
}

pub fn is_strict_descendant(state: &DaemonState, ancestor_id: &str, candidate_id: &str) -> bool {
    ancestor_id != candidate_id && is_same_or_descendant(state, ancestor_id, candidate_id)
}

pub fn node_in_subtree(state: &DaemonState, ancestor_id: &str, node_id: &str) -> bool {
    state
        .get::<v1::PlanNode>(node_id)
        .is_some_and(|node| is_same_or_descendant(state, ancestor_id, &node.owner))
}

fn non_empty(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|s| !s.is_empty())
}

fn holder_authorized_for_agent(
    state: &DaemonState,
    role: CanonicalRole,
    caller_agent_id: &str,
    caller_mission_id: &str,
    holder_id: &str,
) -> bool {
    if holder_id.is_empty() {
        return false;
    }
    if holder_id == caller_agent_id {
        return true;
    }
    if state.get::<v1::Agent>(holder_id).is_some() {
        if canonical_agent_mission(state, holder_id) != Some(caller_mission_id) {
            return false;
        }
        return match role {
            CanonicalRole::Root => true,
            CanonicalRole::Lead | CanonicalRole::Fanout => {
                is_same_or_descendant(state, caller_agent_id, holder_id)
            }
            _ => false,
        };
    }
    if let Some(node) = state.get::<v1::PlanNode>(holder_id) {
        if canonical_node_mission(state, holder_id) != Some(caller_mission_id) {
            return false;
        }
        return match role {
            CanonicalRole::Root => true,
            CanonicalRole::Lead | CanonicalRole::Fanout => {
                is_same_or_descendant(state, caller_agent_id, &node.owner)
            }
            CanonicalRole::Implementer
            | CanonicalRole::HighReasoningImplementer
            | CanonicalRole::Tester => node.owner == caller_agent_id,
            _ => false,
        };
    }
    false
}

pub fn verify_agent_state_fences(
    state: &DaemonState,
    agent_id: &str,
    role_key: &str,
    mission_id: &str,
    owner_epoch: u64,
    pin_generation: u64,
) -> Result<CanonicalRole, Status> {
    let role = CanonicalRole::parse(role_key)
        .ok_or_else(|| Status::permission_denied(format!("unknown agent role {role_key:?}")))?;
    let agent = state
        .get::<v1::Agent>(agent_id)
        .ok_or_else(|| Status::permission_denied("agent not found in canonical registry"))?;
    if CanonicalRole::parse(&agent.role_key) != Some(role) {
        return Err(Status::permission_denied(
            "agent token role does not match canonical agent role",
        ));
    }
    if canonical_agent_mission(state, agent_id) != Some(mission_id) {
        return Err(Status::permission_denied(
            "agent token mission does not match canonical mission",
        ));
    }
    let Some(mission) = state.internal.missions.get(mission_id) else {
        return Err(Status::permission_denied(
            "mission not found in canonical registry",
        ));
    };
    if mission.owner_epoch != owner_epoch {
        return Err(Status::permission_denied(
            "agent token owner_epoch is stale",
        ));
    }
    let current_pin_gen = state
        .get::<v1::Pin>(agent_id)
        .map(|pin| pin.generation)
        .unwrap_or(0);
    if current_pin_gen != pin_generation {
        return Err(Status::permission_denied(
            "agent token pin_generation is stale",
        ));
    }
    Ok(role)
}

pub fn check_agent_token_unrevoked_sql(
    conn: &rusqlite::Connection,
    token_id: &str,
    agent_id: &str,
    role_key: &str,
    mission_id: &str,
    owner_epoch: u64,
    pin_generation: u64,
) -> Result<bool, DaemonError> {
    if token_id.is_empty() {
        return Ok(false);
    }
    let revoked: Option<i64> = conn
        .query_row(
            "SELECT revoked FROM agent_tokens
             WHERE token_id = ?1
               AND agent_id = ?2
               AND role_key = ?3
               AND mission_id = ?4
               AND owner_epoch = ?5
               AND pin_generation = ?6",
            params![
                token_id,
                agent_id,
                role_key,
                mission_id,
                owner_epoch as i64,
                pin_generation as i64
            ],
            |row| row.get(0),
        )
        .optional()?;
    Ok(revoked == Some(0))
}

pub fn verify_actor_active_in_tx(
    conn: &rusqlite::Connection,
    state: &DaemonState,
    actor: &Actor,
) -> Result<(), Status> {
    if state
        .get::<v1::Device>(&actor.device)
        .is_some_and(|device| device.revoked)
    {
        return Err(Status::permission_denied("device revoked"));
    }
    if let ActorKind::Agent {
        token_id,
        agent_id,
        role_key,
        mission_id,
        owner_epoch,
        pin_generation,
    } = &actor.kind
    {
        let active = check_agent_token_unrevoked_sql(
            conn,
            token_id,
            agent_id,
            role_key,
            mission_id,
            *owner_epoch,
            *pin_generation,
        )?;
        if !active {
            return Err(Status::permission_denied("agent token revoked or inactive"));
        }
        verify_agent_state_fences(
            state,
            agent_id,
            role_key,
            mission_id,
            *owner_epoch,
            *pin_generation,
        )?;
    }
    Ok(())
}

pub fn authorize_read(state: &DaemonState, actor: &Actor, scope: &ReadScope) -> Result<(), Status> {
    match &actor.kind {
        ActorKind::Owner => Ok(()),
        ActorKind::Device => match scope {
            ReadScope::OwnerOnly => Err(Status::permission_denied(
                "owner-only read denied for paired device",
            )),
            _ => Ok(()),
        },
        ActorKind::Agent {
            agent_id,
            role_key,
            mission_id,
            owner_epoch,
            pin_generation,
            ..
        } => {
            let role = verify_agent_state_fences(
                state,
                agent_id,
                role_key,
                mission_id,
                *owner_epoch,
                *pin_generation,
            )?;
            authorize_agent_read(state, role, agent_id, mission_id, scope)
        }
    }
}

fn authorize_agent_read(
    state: &DaemonState,
    role: CanonicalRole,
    agent_id: &str,
    mission_id: &str,
    scope: &ReadScope,
) -> Result<(), Status> {
    match scope {
        ReadScope::OwnerOnly | ReadScope::HostAdmin => Err(Status::permission_denied(
            "host/admin read denied for agent actor",
        )),
        ReadScope::Plan {
            mission_id: req_mission,
            node_id,
        } => {
            if !role.has_tool(BuiltInTool::PlanRead) {
                return Err(Status::permission_denied("plan_read capability required"));
            }
            if non_empty(req_mission.as_ref()).is_some_and(|m| m != mission_id) {
                return Err(Status::permission_denied("cross-mission plan read denied"));
            }
            if let Some(nid) = non_empty(node_id.as_ref())
                && state.get::<v1::PlanNode>(nid).is_some()
                && canonical_node_mission(state, nid) != Some(mission_id)
            {
                return Err(Status::permission_denied("cross-mission node read denied"));
            }
            Ok(())
        }
        ReadScope::Contracts {
            mission_id: req_mission,
        } => {
            if !role.has_tool(BuiltInTool::ContractRead) {
                return Err(Status::permission_denied(
                    "contract_read capability required",
                ));
            }
            if non_empty(req_mission.as_ref()).is_some_and(|m| m != mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission contract read denied",
                ));
            }
            Ok(())
        }
        ReadScope::Subtree { root_id } => {
            if !role.has_tool(BuiltInTool::SubtreeRead) {
                return Err(Status::permission_denied(
                    "subtree_read capability required",
                ));
            }
            if root_id.is_empty() {
                return Err(Status::permission_denied(
                    "agent subtree read requires root_id",
                ));
            }
            if canonical_agent_mission(state, root_id) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission subtree read denied",
                ));
            }
            if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                && !is_same_or_descendant(state, agent_id, root_id)
            {
                return Err(Status::permission_denied(
                    "lead/fanout subtree read restricted to own descendants",
                ));
            }
            Ok(())
        }
        ReadScope::Ancestors {
            agent_id: target_agent,
        } => {
            if !role.has_tool(BuiltInTool::SubtreeRead) {
                return Err(Status::permission_denied(
                    "subtree_read capability required",
                ));
            }
            if target_agent.is_empty() {
                return Err(Status::permission_denied(
                    "agent ancestor read requires agent_id",
                ));
            }
            if canonical_agent_mission(state, target_agent) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission ancestor read denied",
                ));
            }
            if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                && !is_same_or_descendant(state, agent_id, target_agent)
            {
                return Err(Status::permission_denied(
                    "lead/fanout ancestor read restricted to own descendants",
                ));
            }
            Ok(())
        }
        ReadScope::Waves { parent_id, wave_id } => {
            if !role.has_tool(BuiltInTool::WaveManage) && !role.has_tool(BuiltInTool::SubtreeRead) {
                return Err(Status::permission_denied(
                    "wave_manage or subtree_read capability required",
                ));
            }
            if let Some(wid) = non_empty(wave_id.as_ref())
                && let Some(wave) = state.get::<v1::Wave>(wid)
            {
                if canonical_agent_mission(state, &wave.parent_id) != Some(mission_id) {
                    return Err(Status::permission_denied("cross-mission wave read denied"));
                }
                if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                    && !is_same_or_descendant(state, agent_id, &wave.parent_id)
                {
                    return Err(Status::permission_denied(
                        "lead/fanout wave read restricted to own descendants",
                    ));
                }
            }
            if let Some(pid) = non_empty(parent_id.as_ref()) {
                if canonical_agent_mission(state, pid) != Some(mission_id) {
                    return Err(Status::permission_denied("cross-mission wave read denied"));
                }
                if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                    && !is_same_or_descendant(state, agent_id, pid)
                {
                    return Err(Status::permission_denied(
                        "lead/fanout wave read restricted to own descendants",
                    ));
                }
            }
            Ok(())
        }
        ReadScope::Thread { thread_id } => {
            let Some(tid) = non_empty(thread_id.as_ref()) else {
                return Ok(());
            };
            let self_thread = state
                .get::<v1::Agent>(agent_id)
                .map(|agent| agent.thread_id.as_str());
            if self_thread == Some(tid) {
                return Ok(());
            }
            let Some(owner) = canonical_thread_agent(state, tid) else {
                return Err(Status::permission_denied("unknown thread denied for agent"));
            };
            if canonical_agent_mission(state, owner) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission thread read denied",
                ));
            }
            if !role.has_tool(BuiltInTool::SubtreeRead) {
                return Err(Status::permission_denied(
                    "cannot read another agent's thread",
                ));
            }
            if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                && !is_same_or_descendant(state, agent_id, owner)
            {
                return Err(Status::permission_denied(
                    "lead/fanout thread read restricted to own descendants",
                ));
            }
            Ok(())
        }
        ReadScope::AgentScoped { target_agent_id } => {
            let Some(tid) = non_empty(target_agent_id.as_ref()) else {
                return Ok(());
            };
            if tid == agent_id {
                return Ok(());
            }
            if canonical_agent_mission(state, tid) != Some(mission_id) {
                return Err(Status::permission_denied("cross-mission agent read denied"));
            }
            if !role.has_tool(BuiltInTool::SubtreeRead) {
                return Err(Status::permission_denied(
                    "cannot read another agent's records",
                ));
            }
            if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                && !is_same_or_descendant(state, agent_id, tid)
            {
                return Err(Status::permission_denied(
                    "lead/fanout read restricted to own descendants",
                ));
            }
            Ok(())
        }
        ReadScope::Artifacts {
            artifact_id,
            mission_id: req_mission,
        } => {
            if non_empty(req_mission.as_ref()).is_some_and(|m| m != mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission artifact read denied",
                ));
            }
            if let Some(aid) = non_empty(artifact_id.as_ref()) {
                let base_id = aid.split('/').next().unwrap_or(aid);
                if let Some(artifact) = state
                    .get::<v1::Artifact>(aid)
                    .or_else(|| state.get::<v1::Artifact>(base_id))
                    && !artifact_readable_by_mission(state, mission_id, agent_id, artifact)
                {
                    return Err(Status::permission_denied(
                        "artifact outside agent mission scope",
                    ));
                }
            }
            Ok(())
        }
        ReadScope::PullRequests { pr_id } => {
            if !role.has_tool(BuiltInTool::PrManage) {
                return Err(Status::permission_denied("pr_manage capability required"));
            }
            if let Some(pid) = non_empty(pr_id.as_ref())
                && let Some(pr) = state.get::<v1::PullRequest>(pid)
                && (pr.lane_id.is_empty()
                    || canonical_node_mission(state, &pr.lane_id) != Some(mission_id))
            {
                return Err(Status::permission_denied("cross-mission PR read denied"));
            }
            Ok(())
        }
        ReadScope::Leases { .. } => {
            if !role.has_tool(BuiltInTool::LeaseManage) {
                return Err(Status::permission_denied(
                    "lease_manage capability required",
                ));
            }
            Ok(())
        }
        ReadScope::Watchers { watcher_id } => {
            if !matches!(role, CanonicalRole::Root | CanonicalRole::Watcher) {
                return Err(Status::permission_denied(
                    "watcher read restricted to root or watcher role",
                ));
            }
            if let Some(wid) = non_empty(watcher_id.as_ref())
                && let Some(watcher) = state.get::<v1::Watcher>(wid)
            {
                if role == CanonicalRole::Watcher && watcher.root_id != agent_id {
                    return Err(Status::permission_denied(
                        "watcher may only inspect its own watcher record",
                    ));
                }
                if canonical_agent_mission(state, &watcher.root_id) != Some(mission_id) {
                    return Err(Status::permission_denied(
                        "cross-mission watcher read denied",
                    ));
                }
            }
            Ok(())
        }
        ReadScope::Search {
            mission_id: req_mission,
        } => {
            if !role.has_tool(BuiltInTool::SubtreeRead) && !role.has_tool(BuiltInTool::PlanRead) {
                return Err(Status::permission_denied("search denied for agent role"));
            }
            if non_empty(req_mission.as_ref()).is_some_and(|m| m != mission_id) {
                return Err(Status::permission_denied("cross-mission search denied"));
            }
            Ok(())
        }
    }
}

pub fn authorize_command(
    state: &DaemonState,
    actor: &Actor,
    action: &CommandAction,
    target: &v1::Target,
) -> Result<(), Status> {
    authorize_command_with_sql(None, state, actor, action, target)
}

pub fn authorize_command_with_sql(
    sql: Option<&rusqlite::Connection>,
    state: &DaemonState,
    actor: &Actor,
    action: &CommandAction,
    target: &v1::Target,
) -> Result<(), Status> {
    match &actor.kind {
        ActorKind::Owner => Ok(()),
        ActorKind::Device => match action {
            CommandAction::OwnerOnly(method) => Err(Status::permission_denied(format!(
                "paired device is not authorized for owner-only command {method}"
            ))),
            _ => Ok(()),
        },
        ActorKind::Agent {
            agent_id,
            role_key,
            mission_id,
            owner_epoch,
            pin_generation,
            ..
        } => {
            let role = verify_agent_state_fences(
                state,
                agent_id,
                role_key,
                mission_id,
                *owner_epoch,
                *pin_generation,
            )?;
            if non_empty(target.mission_id.as_ref()).is_some_and(|m| m != mission_id) {
                return Err(Status::permission_denied("cross-mission mutation denied"));
            }
            if target.owner_epoch != 0 && target.owner_epoch != *owner_epoch {
                return Err(Status::permission_denied(
                    "target owner_epoch does not match agent token",
                ));
            }
            authorize_agent_command(
                sql,
                state,
                role,
                agent_id,
                mission_id,
                &actor.principal,
                action,
                target,
            )
        }
    }
}

fn require_live_node_in_mission(
    state: &DaemonState,
    mission_id: &str,
    node_id: &str,
) -> Result<(), Status> {
    if node_id.is_empty() {
        return Err(Status::permission_denied("target node_id is required"));
    }
    if state.get::<v1::PlanNode>(node_id).is_none() {
        return Err(Status::permission_denied(
            "target node not found in caller mission",
        ));
    }
    if canonical_node_mission(state, node_id) != Some(mission_id) {
        return Err(Status::permission_denied(
            "target node belongs to another mission",
        ));
    }
    Ok(())
}

fn read_sealed_for_authz(
    sql: &rusqlite::Connection,
    state: &DaemonState,
    actor_principal: &str,
    reference: &v1::Ref,
    expected_purpose: v1::StagePurpose,
    consumer: &v1::Target,
) -> Result<Vec<u8>, Status> {
    if reference.kind != STAGED_BATCH_KIND || reference.id.is_empty() {
        return Err(Status::permission_denied("invalid staged batch reference"));
    }
    if !reference.environment_id.is_empty() && reference.environment_id != consumer.environment_id {
        return Err(Status::permission_denied(
            "staged batch environment mismatch",
        ));
    }
    let Some(binding) = state.internal.staged_bindings.get(&reference.id) else {
        return Err(Status::permission_denied(
            "staged batch binding not found for caller",
        ));
    };
    let thread_entity_only_ok = consumer.thread_id.is_some()
        && consumer.entity_id.is_some()
        && binding.target_key
            == target_key(&v1::Target {
                environment_id: consumer.environment_id.clone(),
                mission_id: None,
                thread_id: consumer.thread_id.clone(),
                entity_id: consumer.entity_id.clone(),
                ..Default::default()
            });
    let target_ok = binding.target_key.is_empty()
        || binding.target_key == target_key(consumer)
        || thread_entity_only_ok;
    if binding.principal_id != actor_principal
        || binding.environment_id != consumer.environment_id
        || !target_ok
    {
        return Err(Status::permission_denied(
            "staged batch binding does not match caller or target",
        ));
    }
    let row: Option<(i32, String, Vec<u8>)> = sql
        .query_row(
            "SELECT purpose, digest, body FROM staged_batches WHERE batch_id = ?1",
            params![reference.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(DaemonError::from)?;
    let Some((purpose, saved_digest, body)) = row else {
        return Err(Status::permission_denied("staged batch not sealed"));
    };
    if purpose != expected_purpose as i32 || staged_digest(&body) != saved_digest {
        return Err(Status::permission_denied(
            "staged batch purpose or digest mismatch",
        ));
    }
    Ok(body)
}

fn authorize_agent_artifact_ref(
    state: &DaemonState,
    mission_id: &str,
    agent_id: &str,
    actor_principal: &str,
    target: &v1::Target,
    reference: &v1::Ref,
) -> Result<(), Status> {
    if !reference.environment_id.is_empty() && reference.environment_id != target.environment_id {
        return Err(Status::permission_denied(
            "artifact reference environment mismatch",
        ));
    }
    if reference.id.is_empty() {
        return Ok(());
    }
    if reference.kind == STAGED_BATCH_KIND {
        let Some(binding) = state.internal.staged_bindings.get(&reference.id) else {
            return Err(Status::permission_denied(
                "staged batch binding not found for caller",
            ));
        };
        if binding.principal_id != actor_principal
            || binding.environment_id != target.environment_id
        {
            return Err(Status::permission_denied(
                "staged batch reference does not belong to caller",
            ));
        }
        return Ok(());
    }
    let base_id = reference.id.split('/').next().unwrap_or(&reference.id);
    if let Some(artifact) = state
        .get::<v1::Artifact>(&reference.id)
        .or_else(|| state.get::<v1::Artifact>(base_id))
    {
        if !artifact_readable_by_mission(state, mission_id, agent_id, artifact) {
            return Err(Status::permission_denied(
                "referenced artifact is outside caller mission scope",
            ));
        }
    } else if state.get::<v1::Chunk>(&reference.id).is_some() {
        return Err(Status::permission_denied(
            "referenced chunk has no readable parent artifact",
        ));
    }
    Ok(())
}

fn lookup_live_watcher_by_entity<'a>(
    state: &'a DaemonState,
    eid: &str,
) -> Option<(&'a str, Option<&'a str>)> {
    state
        .tables
        .watchers
        .get_key_value(eid)
        .map(|(wid, watcher)| {
            (
                wid.as_str(),
                canonical_agent_mission(state, &watcher.root_id),
            )
        })
        .or_else(|| {
            state
                .tables
                .watchers
                .iter()
                .find(|(_, watcher)| watcher.root_id == eid)
                .map(|(wid, watcher)| {
                    (
                        wid.as_str(),
                        canonical_agent_mission(state, &watcher.root_id),
                    )
                })
        })
}

fn lookup_removed_watcher_by_entity<'a>(
    state: &'a DaemonState,
    eid: &str,
) -> Option<(&'a str, &'a str)> {
    if !state.tables.watchers.contains_key(eid)
        && let Some((wid, mission)) = state.internal.removed_watcher_missions.get_key_value(eid)
        && !mission.is_empty()
    {
        return Some((wid.as_str(), mission.as_str()));
    }
    let mut matches = state
        .internal
        .removed_watcher_targets
        .iter()
        .filter_map(|(wid, meta)| {
            if state.tables.watchers.contains_key(wid.as_str()) || meta.root_id != eid {
                return None;
            }
            state
                .internal
                .removed_watcher_missions
                .get(wid)
                .filter(|mission| !mission.is_empty())
                .map(|mission| (wid.as_str(), mission.as_str()))
        });
    let first = matches.next()?;
    if matches.any(|(_, mission)| mission != first.1) {
        return None;
    }
    Some(first)
}

fn lookup_live_watcher_by_rule<'a>(
    state: &'a DaemonState,
    rid: &str,
) -> Option<(&'a str, Option<&'a str>)> {
    state
        .tables
        .watchers
        .iter()
        .find(|(_, watcher)| ref_id(&watcher.rule_ref) == rid)
        .map(|(wid, watcher)| {
            (
                wid.as_str(),
                canonical_agent_mission(state, &watcher.root_id),
            )
        })
}

fn lookup_removed_watcher_by_rule<'a>(
    state: &'a DaemonState,
    rid: &str,
    preferred_wid: Option<&str>,
) -> Option<(&'a str, &'a str)> {
    if let Some(wid) = preferred_wid
        && !state.tables.watchers.contains_key(wid)
        && state
            .internal
            .removed_watcher_targets
            .get(wid)
            .is_some_and(|meta| !meta.rule_id.is_empty() && meta.rule_id == rid)
        && let Some((stored_wid, mission)) =
            state.internal.removed_watcher_missions.get_key_value(wid)
        && !mission.is_empty()
    {
        return Some((stored_wid.as_str(), mission.as_str()));
    }
    let mut matches = state
        .internal
        .removed_watcher_targets
        .iter()
        .filter_map(|(wid, meta)| {
            if state.tables.watchers.contains_key(wid.as_str())
                || meta.rule_id.is_empty()
                || meta.rule_id != rid
            {
                return None;
            }
            state
                .internal
                .removed_watcher_missions
                .get(wid)
                .filter(|mission| !mission.is_empty())
                .map(|mission| (wid.as_str(), mission.as_str()))
        });
    let first = matches.next()?;
    if matches.any(|(_, mission)| mission != first.1) {
        return None;
    }
    Some(first)
}

fn resolve_canonical_watcher<'a>(
    state: &'a DaemonState,
    target: &v1::Target,
    rule_ref: Option<&v1::Ref>,
    allow_removed: bool,
) -> Result<(&'a str, Option<&'a str>), Status> {
    if let Some(rule) = rule_ref
        && !rule.environment_id.is_empty()
        && rule.environment_id != target.environment_id
    {
        return Err(Status::permission_denied(
            "watcher rule_ref environment mismatch",
        ));
    }
    let by_entity = match non_empty(target.entity_id.as_ref()) {
        Some(eid) => {
            let found = lookup_live_watcher_by_entity(state, eid).or_else(|| {
                allow_removed
                    .then(|| lookup_removed_watcher_by_entity(state, eid))
                    .flatten()
                    .map(|(wid, mission)| (wid, Some(mission)))
            });
            if found.is_none() {
                return Err(Status::permission_denied("unknown watcher target"));
            }
            found
        }
        None => None,
    };
    let rule_id = rule_ref.map(|r| r.id.as_str()).filter(|id| !id.is_empty());
    let preferred_wid = by_entity.map(|(wid, _)| wid);
    let by_rule = rule_id.and_then(|rid| {
        lookup_live_watcher_by_rule(state, rid).or_else(|| {
            allow_removed
                .then(|| lookup_removed_watcher_by_rule(state, rid, preferred_wid))
                .flatten()
                .map(|(wid, mission)| (wid, Some(mission)))
        })
    });
    if let (Some((wid1, _)), Some((wid2, _))) = (by_entity, by_rule)
        && wid1 != wid2
    {
        return Err(Status::permission_denied(
            "conflicting watcher target and rule_ref",
        ));
    }
    by_entity
        .or(by_rule)
        .ok_or_else(|| Status::permission_denied("watcher target not found"))
}

fn resolve_pr_for_thread<'a>(
    state: &'a DaemonState,
    thread_id: &str,
    target: &v1::Target,
) -> Result<(&'a v1::ReviewThread, &'a v1::PullRequest), Status> {
    if thread_id.is_empty() {
        return Err(Status::permission_denied("PR review thread_id is required"));
    }
    let thread = state
        .get::<v1::ReviewThread>(thread_id)
        .ok_or_else(|| Status::permission_denied("PR review thread not found"))?;
    let pr = state
        .get::<v1::PullRequest>(&thread.pr_id)
        .ok_or_else(|| Status::permission_denied("PR for review thread not found"))?;
    if let Some(eid) = non_empty(target.entity_id.as_ref())
        && eid != thread_id
        && eid != thread.pr_id
    {
        return Err(Status::permission_denied(
            "PR thread target entity_id does not match canonical PR or thread",
        ));
    }
    if let Some(nid) = non_empty(target.node_id.as_ref())
        && (pr.lane_id.is_empty() || nid != pr.lane_id)
    {
        return Err(Status::permission_denied(
            "PR thread target node_id does not match canonical PR lane",
        ));
    }
    Ok((thread, pr))
}

#[allow(clippy::too_many_arguments)]
fn authorize_agent_command(
    sql: Option<&rusqlite::Connection>,
    state: &DaemonState,
    role: CanonicalRole,
    agent_id: &str,
    mission_id: &str,
    actor_principal: &str,
    action: &CommandAction,
    target: &v1::Target,
) -> Result<(), Status> {
    match action {
        CommandAction::StageBatch => {
            if let Some(nid) = non_empty(target.node_id.as_ref()) {
                require_live_node_in_mission(state, mission_id, nid)?;
            }
            if let Some(tid) = non_empty(target.thread_id.as_ref()) {
                let Some(owner) = canonical_thread_agent(state, tid) else {
                    return Err(Status::permission_denied(
                        "unknown thread target denied for staged batch",
                    ));
                };
                if canonical_agent_mission(state, owner) != Some(mission_id) {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch target denied",
                    ));
                }
            }
            if let Some(eid) = non_empty(target.entity_id.as_ref()) {
                if state.get::<v1::Agent>(eid).is_some()
                    && canonical_agent_mission(state, eid) != Some(mission_id)
                {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch entity denied",
                    ));
                }
                if state.get::<v1::PlanNode>(eid).is_some()
                    && canonical_node_mission(state, eid) != Some(mission_id)
                {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch node entity denied",
                    ));
                }
                if let Some(pr) = state.get::<v1::PullRequest>(eid)
                    && (pr.lane_id.is_empty()
                        || canonical_node_mission(state, &pr.lane_id) != Some(mission_id))
                {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch PR entity denied",
                    ));
                }
                if let Some(finding) = state.get::<v1::Finding>(eid)
                    && canonical_node_mission(state, &finding.lane_id) != Some(mission_id)
                {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch finding entity denied",
                    ));
                }
                if let Some(watcher) = state.get::<v1::Watcher>(eid)
                    && canonical_agent_mission(state, &watcher.root_id) != Some(mission_id)
                {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch watcher entity denied",
                    ));
                }
                if let Some(item) = state.get::<v1::QueueItem>(eid)
                    && canonical_thread_agent(state, &item.thread_id)
                        .and_then(|owner| canonical_agent_mission(state, owner))
                        != Some(mission_id)
                {
                    return Err(Status::permission_denied(
                        "cross-mission staged batch queue entity denied",
                    ));
                }
            }
            Ok(())
        }
        CommandAction::UpdateStage {
            check_id,
            waive,
            evidence_ref,
        } => {
            if !role.has_tool(BuiltInTool::StageUpdate) {
                return Err(Status::permission_denied(
                    "stage_update capability required",
                ));
            }
            if *waive && role != CanonicalRole::Root {
                return Err(Status::permission_denied(
                    "only root or owner may waive stage checks",
                ));
            }
            let Some(check) = state.get::<v1::StageCheck>(check_id) else {
                return Err(Status::permission_denied("stage check not found"));
            };
            let Some(stage) = state.get::<v1::Stage>(&check.stage_id) else {
                return Err(Status::permission_denied("stage not found"));
            };
            let Some(owner_ref) = stage.owner.as_ref() else {
                return Err(Status::permission_denied("stage has no verified owner"));
            };
            match owner_ref.kind.as_str() {
                "agents" => {
                    if canonical_agent_mission(state, &owner_ref.id) != Some(mission_id) {
                        return Err(Status::permission_denied(
                            "cross-mission stage update denied",
                        ));
                    }
                    if role != CanonicalRole::Root
                        && !is_same_or_descendant(state, agent_id, &owner_ref.id)
                    {
                        return Err(Status::permission_denied("stage belongs to another agent"));
                    }
                }
                "plan_nodes" => {
                    require_live_node_in_mission(state, mission_id, &owner_ref.id)?;
                    if !matches!(role, CanonicalRole::Root)
                        && !node_in_subtree(state, agent_id, &owner_ref.id)
                    {
                        return Err(Status::permission_denied("stage belongs to another lane"));
                    }
                }
                "missions" if owner_ref.id == mission_id => {}
                "missions" => {
                    return Err(Status::permission_denied(
                        "cross-mission stage update denied",
                    ));
                }
                _ => {
                    return Err(Status::permission_denied(
                        "unsupported stage owner scope for agent",
                    ));
                }
            }
            if let Some(evidence) = evidence_ref.as_ref() {
                authorize_agent_artifact_ref(
                    state,
                    mission_id,
                    agent_id,
                    actor_principal,
                    target,
                    evidence,
                )?;
            }
            Ok(())
        }
        CommandAction::UpdateTodo { todo_id } => {
            if !role.has_tool(BuiltInTool::TodoUpdate) {
                return Err(Status::permission_denied("todo_update capability required"));
            }
            let Some(todo) = state.get::<v1::Todo>(todo_id) else {
                return Err(Status::permission_denied("todo not found"));
            };
            if let Some(eid) = non_empty(target.entity_id.as_ref())
                && eid != todo_id
                && eid != todo.agent_id
            {
                return Err(Status::permission_denied("todo target mismatch"));
            }
            if canonical_agent_mission(state, &todo.agent_id) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission todo update denied",
                ));
            }
            match role {
                CanonicalRole::Root => {}
                CanonicalRole::Lead => {
                    if !is_same_or_descendant(state, agent_id, &todo.agent_id) {
                        return Err(Status::permission_denied(
                            "lead todo_update restricted to own subtree",
                        ));
                    }
                }
                _ => {
                    if todo.agent_id != agent_id {
                        return Err(Status::permission_denied(
                            "worker may only update its own todos",
                        ));
                    }
                }
            }
            Ok(())
        }
        CommandAction::AskParent { context_ref } => {
            if !role.has_tool(BuiltInTool::AskParent) {
                return Err(Status::permission_denied("ask_parent capability required"));
            }
            if non_empty(target.entity_id.as_ref()).is_some_and(|eid| eid != agent_id) {
                return Err(Status::permission_denied(
                    "ask_parent may only originate from the calling agent",
                ));
            }
            if let Some(context) = context_ref.as_ref() {
                authorize_agent_artifact_ref(
                    state,
                    mission_id,
                    agent_id,
                    actor_principal,
                    target,
                    context,
                )?;
            }
            Ok(())
        }
        CommandAction::Escalate => {
            if !role.has_tool(BuiltInTool::Escalate) {
                return Err(Status::permission_denied("escalate capability required"));
            }
            if let Some(eid) = non_empty(target.entity_id.as_ref())
                && state.get::<v1::Agent>(eid).is_some()
            {
                if canonical_agent_mission(state, eid) != Some(mission_id) {
                    return Err(Status::permission_denied("cross-mission escalate denied"));
                }
                if role == CanonicalRole::Watcher && eid != agent_id {
                    return Err(Status::permission_denied(
                        "watcher may only escalate on its own behalf",
                    ));
                }
                if role == CanonicalRole::Lead && !is_same_or_descendant(state, agent_id, eid) {
                    return Err(Status::permission_denied(
                        "lead escalate restricted to own subtree",
                    ));
                }
            }
            Ok(())
        }
        CommandAction::Spawn {
            parent_id,
            child_role_key,
            wave_id,
        } => {
            if !role.has_tool(BuiltInTool::Delegate) {
                return Err(Status::permission_denied("delegate capability required"));
            }
            if canonical_agent_mission(state, parent_id) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "spawn parent must belong to caller mission",
                ));
            }
            if let Some(wid) = non_empty(wave_id.as_ref())
                && let Some(wave) = state.get::<v1::Wave>(wid)
            {
                if canonical_agent_mission(state, &wave.parent_id) != Some(mission_id) {
                    return Err(Status::permission_denied("cross-mission wave spawn denied"));
                }
                if role == CanonicalRole::Lead
                    && !is_same_or_descendant(state, agent_id, &wave.parent_id)
                {
                    return Err(Status::permission_denied(
                        "lead may only spawn into waves inside its own subtree",
                    ));
                }
            }
            match role {
                CanonicalRole::Root => {}
                CanonicalRole::Lead => {
                    if !is_same_or_descendant(state, agent_id, parent_id) {
                        return Err(Status::permission_denied(
                            "lead may only spawn within its own subtree",
                        ));
                    }
                }
                CanonicalRole::Fanout => {
                    if parent_id != agent_id {
                        return Err(Status::permission_denied(
                            "fanout may only spawn direct children",
                        ));
                    }
                    let child_role = CanonicalRole::parse(child_role_key).ok_or_else(|| {
                        Status::permission_denied("fanout spawn requires a valid leaf worker role")
                    })?;
                    if !child_role.is_leaf_worker() {
                        return Err(Status::permission_denied(
                            "fanout may only spawn leaf workers, never nested leads or coordinators",
                        ));
                    }
                    let Some(wid) = non_empty(wave_id.as_ref()) else {
                        return Err(Status::permission_denied(
                            "fanout spawn must target its own wave",
                        ));
                    };
                    if let Some(wave) = state.get::<v1::Wave>(wid)
                        && wave.parent_id != agent_id
                    {
                        return Err(Status::permission_denied(
                            "fanout may only spawn into its own wave",
                        ));
                    }
                }
                _ => return Err(Status::permission_denied("delegate capability required")),
            }
            Ok(())
        }
        CommandAction::OpenWave { parent_id } => {
            if !role.has_tool(BuiltInTool::WaveManage) {
                return Err(Status::permission_denied("wave_manage capability required"));
            }
            if canonical_agent_mission(state, parent_id) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "wave parent must belong to caller mission",
                ));
            }
            if role == CanonicalRole::Fanout && parent_id != agent_id {
                return Err(Status::permission_denied(
                    "fanout may only open its own wave",
                ));
            }
            if role == CanonicalRole::Lead && !is_same_or_descendant(state, agent_id, parent_id) {
                return Err(Status::permission_denied(
                    "lead may only open waves inside its own subtree",
                ));
            }
            Ok(())
        }
        CommandAction::SealWave { wave_id } => {
            if !role.has_tool(BuiltInTool::WaveManage) {
                return Err(Status::permission_denied("wave_manage capability required"));
            }
            let Some(wave) = state.get::<v1::Wave>(wave_id) else {
                return Err(Status::permission_denied("wave not found"));
            };
            if canonical_agent_mission(state, &wave.parent_id) != Some(mission_id) {
                return Err(Status::permission_denied("cross-mission seal_wave denied"));
            }
            if role == CanonicalRole::Fanout && wave.parent_id != agent_id {
                return Err(Status::permission_denied(
                    "fanout may only seal its own wave",
                ));
            }
            if role == CanonicalRole::Lead
                && !is_same_or_descendant(state, agent_id, &wave.parent_id)
            {
                return Err(Status::permission_denied(
                    "lead may only seal waves inside its own subtree",
                ));
            }
            Ok(())
        }
        CommandAction::AgentControl {
            queue_item_id,
            allow_thread_fallback,
        } => {
            if !role.has_tool(BuiltInTool::AgentControl) {
                return Err(Status::permission_denied(
                    "agent_control capability required",
                ));
            }
            let target_agent = if let Some(item_id) = non_empty(queue_item_id.as_ref()) {
                let item = state
                    .get::<v1::QueueItem>(item_id)
                    .ok_or_else(|| Status::permission_denied("queue item not found"))?;
                if non_empty(target.entity_id.as_ref()).is_some_and(|eid| eid != item_id) {
                    return Err(Status::permission_denied("queue item target mismatch"));
                }
                if non_empty(target.thread_id.as_ref()).is_some_and(|tid| tid != item.thread_id) {
                    return Err(Status::permission_denied("queue item thread mismatch"));
                }
                canonical_thread_agent(state, &item.thread_id).ok_or_else(|| {
                    Status::permission_denied(
                        "agent_control requires a canonical target agent in caller mission",
                    )
                })?
            } else if *allow_thread_fallback {
                if let Some(eid) = non_empty(target.entity_id.as_ref()) {
                    let agent = state.get::<v1::Agent>(eid).ok_or_else(|| {
                        Status::permission_denied("agent_control target agent not found")
                    })?;
                    if non_empty(target.thread_id.as_ref())
                        .is_some_and(|tid| tid != agent.thread_id)
                    {
                        return Err(Status::permission_denied(
                            "agent_control entity_id and thread_id mismatch",
                        ));
                    }
                    eid
                } else {
                    non_empty(target.thread_id.as_ref())
                        .and_then(|tid| canonical_thread_agent(state, tid))
                        .ok_or_else(|| {
                            Status::permission_denied(
                                "agent_control requires a canonical target agent in caller mission",
                            )
                        })?
                }
            } else {
                let eid = non_empty(target.entity_id.as_ref()).ok_or_else(|| {
                    Status::permission_denied("agent_control requires target entity_id")
                })?;
                let agent = state.get::<v1::Agent>(eid).ok_or_else(|| {
                    Status::permission_denied("agent_control target agent not found")
                })?;
                if non_empty(target.thread_id.as_ref()).is_some_and(|tid| tid != agent.thread_id) {
                    return Err(Status::permission_denied(
                        "agent_control entity_id and thread_id mismatch",
                    ));
                }
                eid
            };
            if canonical_agent_mission(state, target_agent) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission agent_control denied",
                ));
            }
            if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                && !is_strict_descendant(state, agent_id, target_agent)
            {
                return Err(Status::permission_denied(
                    "lead/fanout agent_control restricted to direct descendants",
                ));
            }
            Ok(())
        }
        CommandAction::StopSubtree { scope_ref } => {
            if !role.has_tool(BuiltInTool::AgentControl) {
                return Err(Status::permission_denied(
                    "agent_control capability required",
                ));
            }
            let Some(scope) = scope_ref.as_ref().filter(|r| !r.id.is_empty()) else {
                return Err(Status::permission_denied(
                    "stop_subtree requires a canonical scope_ref",
                ));
            };
            if !scope.kind.is_empty() && !matches!(scope.kind.as_str(), "agent" | "agents") {
                return Err(Status::permission_denied(
                    "stop_subtree scope_ref must reference an agent",
                ));
            }
            if !scope.environment_id.is_empty() && scope.environment_id != target.environment_id {
                return Err(Status::permission_denied(
                    "stop_subtree scope_ref environment mismatch",
                ));
            }
            let Some(scope_agent) = state.get::<v1::Agent>(&scope.id) else {
                return Err(Status::permission_denied(
                    "stop_subtree scope_ref agent not found",
                ));
            };
            if non_empty(target.entity_id.as_ref()).is_some_and(|eid| eid != scope.id) {
                return Err(Status::permission_denied(
                    "stop_subtree target entity_id does not match scope_ref",
                ));
            }
            if non_empty(target.thread_id.as_ref()).is_some_and(|tid| tid != scope_agent.thread_id)
            {
                return Err(Status::permission_denied(
                    "stop_subtree target thread_id does not match scope_ref",
                ));
            }
            if canonical_agent_mission(state, &scope.id) != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission stop_subtree denied",
                ));
            }
            if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                && !is_strict_descendant(state, agent_id, &scope.id)
            {
                return Err(Status::permission_denied(
                    "lead/fanout stop_subtree restricted to own descendants",
                ));
            }
            for (member_id, _) in crate::mission::descendants(state, &scope.id) {
                if canonical_agent_mission(state, &member_id) != Some(mission_id) {
                    return Err(Status::permission_denied(
                        "stop_subtree includes agent outside caller mission",
                    ));
                }
            }
            Ok(())
        }
        CommandAction::StopAll { scope_ref } => {
            if role != CanonicalRole::Root {
                return Err(Status::permission_denied(
                    "tree-wide stop/pause/resume requires root or owner",
                ));
            }
            let Some(scope) = scope_ref.as_ref().filter(|r| !r.id.is_empty()) else {
                return Err(Status::permission_denied(
                    "stop_all requires a canonical mission scope_ref",
                ));
            };
            if !matches!(scope.kind.as_str(), "mission" | "missions") {
                return Err(Status::permission_denied(
                    "stop_all scope_ref must target a mission",
                ));
            }
            if !scope.environment_id.is_empty() && scope.environment_id != target.environment_id {
                return Err(Status::permission_denied(
                    "stop_all scope_ref environment mismatch",
                ));
            }
            if scope.id != mission_id || state.get::<v1::Mission>(&scope.id).is_none() {
                return Err(Status::permission_denied("cross-mission stop_all denied"));
            }
            if non_empty(target.mission_id.as_ref()).is_some_and(|mid| mid != scope.id) {
                return Err(Status::permission_denied(
                    "stop_all target mission_id does not match scope_ref",
                ));
            }
            if non_empty(target.entity_id.as_ref()).is_some_and(|eid| eid != scope.id) {
                return Err(Status::permission_denied(
                    "stop_all target entity_id does not match scope_ref",
                ));
            }
            Ok(())
        }
        CommandAction::RootTreeControl => {
            if role != CanonicalRole::Root {
                return Err(Status::permission_denied(
                    "tree-wide stop/pause/resume requires root or owner",
                ));
            }
            if non_empty(target.mission_id.as_ref()) != Some(mission_id)
                || state.get::<v1::Mission>(mission_id).is_none()
            {
                return Err(Status::permission_denied(
                    "tree-wide pause/resume requires caller mission target",
                ));
            }
            Ok(())
        }
        CommandAction::SetWatcher { rule_ref, action } => {
            if role != CanonicalRole::Root {
                return Err(Status::permission_denied(
                    "set_watcher requires root or owner",
                ));
            }
            let allow_removed = *action == Some(v1::WatcherAction::Remove as i32);
            let (_wid, watcher_mission) =
                resolve_canonical_watcher(state, target, rule_ref.as_ref(), allow_removed)?;
            if watcher_mission != Some(mission_id) {
                return Err(Status::permission_denied(
                    "cross-mission watcher mutation denied",
                ));
            }
            Ok(())
        }
        CommandAction::NotifyWatcherParent { watcher_id } => {
            if !role.has_tool(BuiltInTool::WatcherNotify) {
                return Err(Status::permission_denied(
                    "watcher_notify capability required",
                ));
            }
            let Some(watcher) = state.get::<v1::Watcher>(watcher_id) else {
                return Err(Status::permission_denied("watcher not found"));
            };
            if watcher.root_id != agent_id
                || canonical_agent_mission(state, &watcher.root_id) != Some(mission_id)
            {
                return Err(Status::permission_denied(
                    "watcher may only notify for its own watcher record",
                ));
            }
            Ok(())
        }
        CommandAction::PlanEdit { patch_ref } => {
            if !role.has_tool(BuiltInTool::PlanEdit) {
                return Err(Status::permission_denied("plan_edit capability required"));
            }
            let Some(nid) = non_empty(target.node_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "plan_edit requires target node_id",
                ));
            };
            require_live_node_in_mission(state, mission_id, nid)?;
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, nid) {
                return Err(Status::permission_denied(
                    "lead plan_edit restricted to own subtree",
                ));
            }
            if let Some(patch) = patch_ref
                && patch.kind == "owner"
                && !patch.id.is_empty()
            {
                if canonical_agent_mission(state, &patch.id) != Some(mission_id) {
                    return Err(Status::permission_denied(
                        "plan_edit owner patch outside caller mission",
                    ));
                }
                if role == CanonicalRole::Lead && !is_same_or_descendant(state, agent_id, &patch.id)
                {
                    return Err(Status::permission_denied(
                        "lead plan_edit owner patch restricted to own subtree",
                    ));
                }
            }
            Ok(())
        }
        CommandAction::RunReady { selection_ref } => {
            if !role.has_tool(BuiltInTool::PlanEdit) {
                return Err(Status::permission_denied("plan_edit capability required"));
            }
            if non_empty(target.mission_id.as_ref()) != Some(mission_id)
                || state.get::<v1::Mission>(mission_id).is_none()
            {
                return Err(Status::permission_denied(
                    "run_ready requires caller mission target",
                ));
            }
            match selection_ref {
                None => {
                    if role != CanonicalRole::Root {
                        return Err(Status::permission_denied(
                            "non-root run_ready requires an explicit selection_ref within own subtree",
                        ));
                    }
                    Ok(())
                }
                Some(sel) => {
                    let selected_ids: BTreeSet<String> = if sel.kind == STAGED_BATCH_KIND {
                        let sql = sql.ok_or_else(|| {
                            Status::permission_denied(
                                "staged run_ready authorization requires ledger transaction",
                            )
                        })?;
                        let bytes = read_sealed_for_authz(
                            sql,
                            state,
                            actor_principal,
                            sel,
                            v1::StagePurpose::RunSelection,
                            target,
                        )?;
                        let (ids, _) = decode_run_selection_bytes(&bytes).map_err(|_| {
                            Status::permission_denied("invalid staged run_ready selection")
                        })?;
                        ids
                    } else if !sel.id.is_empty() {
                        if !sel.environment_id.is_empty()
                            && sel.environment_id != target.environment_id
                        {
                            return Err(Status::permission_denied(
                                "run_ready selection_ref environment mismatch",
                            ));
                        }
                        BTreeSet::from([sel.id.clone()])
                    } else {
                        return Err(Status::permission_denied("empty run_ready selection_ref"));
                    };
                    if selected_ids.is_empty() {
                        return Err(Status::permission_denied("empty run_ready selection"));
                    }
                    for nid in &selected_ids {
                        require_live_node_in_mission(state, mission_id, nid)?;
                        if role != CanonicalRole::Root && !node_in_subtree(state, agent_id, nid) {
                            return Err(Status::permission_denied(
                                "lead run_ready restricted to own subtree",
                            ));
                        }
                    }
                    Ok(())
                }
            }
        }
        CommandAction::ReviewDelta => {
            if role != CanonicalRole::Root {
                return Err(Status::permission_denied(
                    "review_delta requires root or owner",
                ));
            }
            Ok(())
        }
        CommandAction::PlanCompact {
            selection,
            selection_ref,
        } => {
            if !role.has_tool(BuiltInTool::PlanCompact) {
                return Err(Status::permission_denied(
                    "plan_compact requires root or owner",
                ));
            }
            let preconditions = match (selection.is_empty(), selection_ref.as_ref()) {
                (false, None) if selection.len() <= MAX_COMPACT_SELECTION => selection.clone(),
                (true, Some(sel_ref)) => {
                    let sql = sql.ok_or_else(|| {
                        Status::permission_denied(
                            "staged plan_compact authorization requires ledger transaction",
                        )
                    })?;
                    let bytes = read_sealed_for_authz(
                        sql,
                        state,
                        actor_principal,
                        sel_ref,
                        v1::StagePurpose::PlanCompactSelection,
                        target,
                    )?;
                    let mut slice = bytes.as_slice();
                    let mut rows = Vec::new();
                    while !slice.is_empty() {
                        rows.push(
                            v1::NodeRevisionPrecondition::decode_length_delimited(&mut slice)
                                .map_err(|_| {
                                    Status::permission_denied("invalid staged compact selection")
                                })?,
                        );
                    }
                    rows
                }
                _ => {
                    return Err(Status::permission_denied(
                        "plan_compact requires inline selection or staged selection_ref",
                    ));
                }
            };
            if preconditions.is_empty() {
                return Err(Status::permission_denied("empty plan_compact selection"));
            }
            for item in &preconditions {
                if item.node_id.is_empty() {
                    return Err(Status::permission_denied(
                        "plan_compact selection contains empty node_id",
                    ));
                }
                if state.get::<v1::PlanNode>(&item.node_id).is_some() {
                    require_live_node_in_mission(state, mission_id, &item.node_id)?;
                    if role != CanonicalRole::Root
                        && !node_in_subtree(state, agent_id, &item.node_id)
                    {
                        return Err(Status::permission_denied(
                            "plan_compact restricted to own subtree",
                        ));
                    }
                } else {
                    // Own-mission archived nodes remain authorized so idempotent retries can replay.
                    let archived_in_mission = sql
                        .and_then(|conn| {
                            conn.query_row(
                                "SELECT 1 FROM archived_plan_nodes WHERE mission_id = ?1 AND node_id = ?2 LIMIT 1",
                                params![mission_id, item.node_id],
                                |_| Ok(()),
                            )
                            .optional()
                            .ok()
                        })
                        .flatten()
                        .is_some();
                    if role != CanonicalRole::Root || !archived_in_mission {
                        return Err(Status::permission_denied(
                            "plan_compact selection contains node outside caller mission",
                        ));
                    }
                }
            }
            Ok(())
        }
        CommandAction::GrantFiles => {
            if !role.has_tool(BuiltInTool::FileGrant) {
                return Err(Status::permission_denied("file_grant capability required"));
            }
            let Some(nid) = non_empty(target.node_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "file_grant requires target node_id",
                ));
            };
            require_live_node_in_mission(state, mission_id, nid)?;
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, nid) {
                return Err(Status::permission_denied(
                    "lead file_grant restricted to own subtree",
                ));
            }
            Ok(())
        }
        CommandAction::ReleaseFiles { grant_id } => {
            if !role.has_tool(BuiltInTool::FileGrant) {
                return Err(Status::permission_denied("file_grant capability required"));
            }
            let Some(gid) = non_empty(grant_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "release_files requires grant_ref",
                ));
            };
            for lock in state.tables.file_locks.values() {
                if lock.grant_ref.as_ref().is_some_and(|g| g.id == gid) {
                    if non_empty(target.node_id.as_ref())
                        .is_some_and(|nid| nid != lock.holder_lane_id)
                    {
                        return Err(Status::permission_denied(
                            "release_files target node_id mismatch",
                        ));
                    }
                    require_live_node_in_mission(state, mission_id, &lock.holder_lane_id)?;
                    if role == CanonicalRole::Lead
                        && !node_in_subtree(state, agent_id, &lock.holder_lane_id)
                    {
                        return Err(Status::permission_denied(
                            "lead release_files restricted to own subtree",
                        ));
                    }
                }
            }
            Ok(())
        }
        CommandAction::PublishContract { signature_ref } => {
            if !role.has_tool(BuiltInTool::ContractPublish) {
                return Err(Status::permission_denied(
                    "contract_publish capability required",
                ));
            }
            let Some(nid) = non_empty(target.node_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "contract_publish requires target node_id",
                ));
            };
            require_live_node_in_mission(state, mission_id, nid)?;
            match role {
                CanonicalRole::Root => {}
                CanonicalRole::Lead => {
                    if !node_in_subtree(state, agent_id, nid) {
                        return Err(Status::permission_denied(
                            "lead contract_publish restricted to own subtree",
                        ));
                    }
                }
                CanonicalRole::HighReasoningImplementer => {
                    let Some(node) = state.get::<v1::PlanNode>(nid) else {
                        return Err(Status::permission_denied(
                            "high_reasoning_implementer requires an existing assigned seam node",
                        ));
                    };
                    if node.owner != agent_id || node.kind != Some(v1::PlanNodeKind::Seam as i32) {
                        return Err(Status::permission_denied(
                            "high_reasoning_implementer may only publish contracts on its own assigned seam node",
                        ));
                    }
                }
                _ => {
                    return Err(Status::permission_denied(
                        "contract_publish capability required",
                    ));
                }
            }
            if let Some(signature) = signature_ref.as_ref() {
                authorize_agent_artifact_ref(
                    state,
                    mission_id,
                    agent_id,
                    actor_principal,
                    target,
                    signature,
                )?;
            }
            Ok(())
        }
        CommandAction::LeaseAcquire { holder_id } => {
            if !role.has_tool(BuiltInTool::LeaseManage) {
                return Err(Status::permission_denied(
                    "lease_manage capability required",
                ));
            }
            if !holder_authorized_for_agent(state, role, agent_id, mission_id, holder_id) {
                return Err(Status::permission_denied(
                    "lease holder_id is outside caller authority",
                ));
            }
            Ok(())
        }
        CommandAction::LeaseRelease { lease_id } => {
            if !role.has_tool(BuiltInTool::LeaseManage) {
                return Err(Status::permission_denied(
                    "lease_manage capability required",
                ));
            }
            if let Some(lease) = state.get::<v1::Lease>(lease_id)
                && !holder_authorized_for_agent(state, role, agent_id, mission_id, &lease.holder_id)
            {
                return Err(Status::permission_denied(
                    "cannot release a lease held outside caller authority",
                ));
            }
            Ok(())
        }
        CommandAction::LeaseCancelWait { waiter_id } => {
            if !role.has_tool(BuiltInTool::LeaseManage) {
                return Err(Status::permission_denied(
                    "lease_manage capability required",
                ));
            }
            if let Some(waiter) = state.get::<v1::Waiter>(waiter_id)
                && !holder_authorized_for_agent(
                    state,
                    role,
                    agent_id,
                    mission_id,
                    &waiter.holder_id,
                )
            {
                return Err(Status::permission_denied(
                    "cannot cancel a waiter held outside caller authority",
                ));
            }
            Ok(())
        }
        CommandAction::PlanVerifyLane => {
            if !role.has_tool(BuiltInTool::LaneVerify) || role == CanonicalRole::Reviewer {
                return Err(Status::permission_denied(
                    "lane_verify mutation capability required",
                ));
            }
            let Some(nid) = non_empty(target.node_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "lane_verify requires target node_id",
                ));
            };
            require_live_node_in_mission(state, mission_id, nid)?;
            match role {
                CanonicalRole::Root | CanonicalRole::Tester => {}
                CanonicalRole::Lead | CanonicalRole::Fanout => {
                    if !node_in_subtree(state, agent_id, nid) {
                        return Err(Status::permission_denied(
                            "lead/fanout lane_verify restricted to own subtree",
                        ));
                    }
                }
                CanonicalRole::Implementer | CanonicalRole::HighReasoningImplementer => {
                    if !state
                        .get::<v1::PlanNode>(nid)
                        .is_some_and(|node| node.owner == agent_id)
                    {
                        return Err(Status::permission_denied(
                            "implementer may only verify its own assigned lane",
                        ));
                    }
                }
                _ => {
                    return Err(Status::permission_denied(
                        "lane_verify mutation capability required",
                    ));
                }
            }
            Ok(())
        }
        CommandAction::ReviewSubmit { verdict } => {
            if !role.has_tool(BuiltInTool::ReviewSubmit) {
                return Err(Status::permission_denied(
                    "review_submit restricted to reviewer or spec_reviewer",
                ));
            }
            let Some(nid) = non_empty(target.node_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "review_submit requires target node_id",
                ));
            };
            require_live_node_in_mission(state, mission_id, nid)?;
            let Some(verdict) = verdict.as_ref() else {
                return Err(Status::permission_denied("review verdict is required"));
            };
            let mut affected_nodes: Vec<String> = verdict
                .blocking_findings
                .iter()
                .map(|f| f.affected_node_id.clone())
                .chain(
                    verdict
                        .follow_ups
                        .iter()
                        .map(|f| f.affected_node_id.clone()),
                )
                .collect();
            let mut evidence_refs: Vec<v1::Ref> = verdict
                .blocking_findings
                .iter()
                .filter_map(|f| f.evidence_ref.clone())
                .chain(
                    verdict
                        .follow_ups
                        .iter()
                        .filter_map(|f| f.evidence_ref.clone()),
                )
                .collect();
            if let Some(batch_ref) = &verdict.batch_ref {
                let sql = sql.ok_or_else(|| {
                    Status::permission_denied(
                        "staged review_submit authorization requires ledger transaction",
                    )
                })?;
                let bytes = read_sealed_for_authz(
                    sql,
                    state,
                    actor_principal,
                    batch_ref,
                    v1::StagePurpose::ReviewVerdict,
                    target,
                )?;
                let sealed = v1::ReviewVerdict::decode(bytes.as_slice()).map_err(|_| {
                    Status::permission_denied("invalid staged review verdict batch")
                })?;
                if sealed.batch_ref.is_some() {
                    return Err(Status::permission_denied(
                        "nested staged review verdict batch denied",
                    ));
                }
                for finding in sealed.blocking_findings {
                    affected_nodes.push(finding.affected_node_id);
                    if let Some(evidence) = finding.evidence_ref {
                        evidence_refs.push(evidence);
                    }
                }
                for follow_up in sealed.follow_ups {
                    affected_nodes.push(follow_up.affected_node_id);
                    if let Some(evidence) = follow_up.evidence_ref {
                        evidence_refs.push(evidence);
                    }
                }
            }
            for affected_id in &affected_nodes {
                require_live_node_in_mission(state, mission_id, affected_id)?;
                if matches!(role, CanonicalRole::Lead | CanonicalRole::Fanout)
                    && !node_in_subtree(state, agent_id, affected_id)
                {
                    return Err(Status::permission_denied(
                        "review_submit affected node outside caller subtree",
                    ));
                }
            }
            for evidence in &evidence_refs {
                authorize_agent_artifact_ref(
                    state,
                    mission_id,
                    agent_id,
                    actor_principal,
                    target,
                    evidence,
                )?;
            }
            Ok(())
        }
        CommandAction::TriageFinding {
            disposition,
            assignee,
            prerequisite,
        } => {
            if !role.has_tool(BuiltInTool::FindingTriage) {
                return Err(Status::permission_denied(
                    "finding_triage restricted to root or lead",
                ));
            }
            let Some(fid) = non_empty(target.entity_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "finding_triage requires target entity_id",
                ));
            };
            let Some(finding) = state.get::<v1::Finding>(fid) else {
                return Err(Status::permission_denied("finding not found"));
            };
            if non_empty(target.node_id.as_ref()).is_some_and(|nid| nid != finding.lane_id) {
                return Err(Status::permission_denied(
                    "finding_triage target node_id mismatch",
                ));
            }
            require_live_node_in_mission(state, mission_id, &finding.lane_id)?;
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, &finding.lane_id) {
                return Err(Status::permission_denied(
                    "lead finding_triage restricted to own subtree",
                ));
            }
            if !finding.source_lane_id.is_empty() {
                require_live_node_in_mission(state, mission_id, &finding.source_lane_id)?;
                if role == CanonicalRole::Lead
                    && !node_in_subtree(state, agent_id, &finding.source_lane_id)
                {
                    return Err(Status::permission_denied(
                        "lead finding_triage source_lane outside own subtree",
                    ));
                }
            }
            if *disposition == Some(v1::TriageDisposition::BoundLane as i32)
                && prerequisite.is_none()
            {
                return Err(Status::permission_denied(
                    "bound_lane triage requires prerequisite node",
                ));
            }
            if let Some(prereq) = prerequisite {
                if prereq.id.is_empty()
                    || (!prereq.environment_id.is_empty()
                        && prereq.environment_id != target.environment_id)
                {
                    return Err(Status::permission_denied(
                        "invalid finding_triage prerequisite ref",
                    ));
                }
                require_live_node_in_mission(state, mission_id, &prereq.id)?;
                if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, &prereq.id) {
                    return Err(Status::permission_denied(
                        "lead finding_triage prerequisite outside own subtree",
                    ));
                }
            }
            if *disposition == Some(v1::TriageDisposition::FixNow as i32)
                && non_empty(assignee.as_ref()).is_none()
            {
                return Err(Status::permission_denied(
                    "fix_now triage requires assignee agent",
                ));
            }
            if let Some(assignee_id) = non_empty(assignee.as_ref()) {
                if state.get::<v1::Agent>(assignee_id).is_none()
                    || canonical_agent_mission(state, assignee_id) != Some(mission_id)
                {
                    return Err(Status::permission_denied(
                        "finding_triage assignee outside caller mission",
                    ));
                }
                if role == CanonicalRole::Lead
                    && !is_same_or_descendant(state, agent_id, assignee_id)
                {
                    return Err(Status::permission_denied(
                        "lead finding_triage assignee outside own subtree",
                    ));
                }
            }
            Ok(())
        }
        CommandAction::UpdateFinding { evidence_ref } => {
            if !role.has_tool(BuiltInTool::FindingUpdate) {
                return Err(Status::permission_denied(
                    "finding_update capability required",
                ));
            }
            let Some(fid) = non_empty(target.entity_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "finding_update requires target entity_id",
                ));
            };
            let Some(finding) = state.get::<v1::Finding>(fid) else {
                return Err(Status::permission_denied("finding not found"));
            };
            if non_empty(target.node_id.as_ref()).is_some_and(|nid| nid != finding.lane_id) {
                return Err(Status::permission_denied(
                    "finding_update target node_id mismatch",
                ));
            }
            require_live_node_in_mission(state, mission_id, &finding.lane_id)?;
            if !finding.source_lane_id.is_empty() {
                require_live_node_in_mission(state, mission_id, &finding.source_lane_id)?;
            }
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, &finding.lane_id) {
                return Err(Status::permission_denied(
                    "lead finding_update restricted to own subtree",
                ));
            }
            if matches!(
                role,
                CanonicalRole::Implementer | CanonicalRole::HighReasoningImplementer
            ) && !state
                .get::<v1::PlanNode>(&finding.lane_id)
                .is_some_and(|node| node.owner == agent_id)
            {
                return Err(Status::permission_denied(
                    "implementer may only update findings on its own assigned lane",
                ));
            }
            if let Some(evidence) = evidence_ref.as_ref() {
                authorize_agent_artifact_ref(
                    state,
                    mission_id,
                    agent_id,
                    actor_principal,
                    target,
                    evidence,
                )?;
            }
            Ok(())
        }
        CommandAction::LaneComplete => {
            if !role.has_tool(BuiltInTool::LaneComplete) {
                return Err(Status::permission_denied(
                    "lane_complete restricted to root or lead",
                ));
            }
            let Some(nid) = non_empty(target.node_id.as_ref()) else {
                return Err(Status::permission_denied(
                    "lane_complete requires target node_id",
                ));
            };
            require_live_node_in_mission(state, mission_id, nid)?;
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, nid) {
                return Err(Status::permission_denied(
                    "lead lane_complete restricted to own subtree",
                ));
            }
            Ok(())
        }
        CommandAction::RetryLanding { stage_receipt } => {
            if !role.has_tool(BuiltInTool::LaneComplete) {
                return Err(Status::permission_denied(
                    "lane_complete restricted to root or lead",
                ));
            }
            let Some(stage_ref) = stage_receipt.as_ref().filter(|r| !r.id.is_empty()) else {
                return Err(Status::permission_denied(
                    "retry_landing requires stage_receipt",
                ));
            };
            if !stage_ref.environment_id.is_empty()
                && stage_ref.environment_id != target.environment_id
            {
                return Err(Status::permission_denied(
                    "retry_landing stage_receipt environment mismatch",
                ));
            }
            let Some(stage) = state.get::<v1::LandingStage>(&stage_ref.id) else {
                return Err(Status::permission_denied("landing stage not found"));
            };
            if non_empty(target.node_id.as_ref()).is_some_and(|nid| nid != stage.lane_id) {
                return Err(Status::permission_denied(
                    "retry_landing target node_id mismatch",
                ));
            }
            if non_empty(target.entity_id.as_ref())
                .is_some_and(|eid| eid != stage_ref.id && eid != stage.lane_id)
            {
                return Err(Status::permission_denied(
                    "retry_landing target entity_id mismatch",
                ));
            }
            require_live_node_in_mission(state, mission_id, &stage.lane_id)?;
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, &stage.lane_id) {
                return Err(Status::permission_denied(
                    "lead retry_landing restricted to own subtree",
                ));
            }
            Ok(())
        }
        CommandAction::PrMutate { pr_id, thread_id } => {
            if !matches!(role, CanonicalRole::Root | CanonicalRole::Lead) {
                return Err(Status::permission_denied(
                    "pr write actions restricted to root or lead",
                ));
            }
            let pr = if let Some(tid) = non_empty(thread_id.as_ref()) {
                let (_thread, pr) = resolve_pr_for_thread(state, tid, target)?;
                pr
            } else {
                let pid = non_empty(pr_id.as_ref())
                    .ok_or_else(|| Status::permission_denied("PR target is required"))?;
                let pr = state
                    .get::<v1::PullRequest>(pid)
                    .ok_or_else(|| Status::permission_denied("PR not found"))?;
                if non_empty(target.node_id.as_ref())
                    .is_some_and(|nid| pr.lane_id.is_empty() || nid != pr.lane_id)
                {
                    return Err(Status::permission_denied("PR target node_id mismatch"));
                }
                pr
            };
            if pr.lane_id.is_empty() {
                return Err(Status::permission_denied(
                    "unlinked PR has no verified mission scope",
                ));
            }
            require_live_node_in_mission(state, mission_id, &pr.lane_id)?;
            if role == CanonicalRole::Lead && !node_in_subtree(state, agent_id, &pr.lane_id) {
                return Err(Status::permission_denied(
                    "lead PR mutation restricted to own subtree",
                ));
            }
            Ok(())
        }
        CommandAction::OwnerOnly(method) | CommandAction::OwnerOrDeviceOnly(method) => {
            Err(Status::permission_denied(format!(
                "agent role {} is not authorized for {method}",
                role.as_str()
            )))
        }
    }
}

pub fn agent_mission(actor: &Actor) -> Option<&str> {
    match &actor.kind {
        ActorKind::Agent { mission_id, .. } => Some(mission_id.as_str()),
        ActorKind::Owner | ActorKind::Device => None,
    }
}

pub fn agent_can_see_agent(state: &DaemonState, actor: &Actor, candidate_agent_id: &str) -> bool {
    match &actor.kind {
        ActorKind::Owner | ActorKind::Device => true,
        ActorKind::Agent {
            agent_id,
            role_key,
            mission_id,
            ..
        } => {
            if candidate_agent_id == agent_id {
                return true;
            }
            if canonical_agent_mission(state, candidate_agent_id) != Some(mission_id.as_str()) {
                return false;
            }
            match CanonicalRole::parse(role_key) {
                Some(CanonicalRole::Lead | CanonicalRole::Fanout) => {
                    is_same_or_descendant(state, agent_id, candidate_agent_id)
                }
                Some(role) if role.has_tool(BuiltInTool::SubtreeRead) => true,
                _ => false,
            }
        }
    }
}

pub fn agent_can_see_node(state: &DaemonState, actor: &Actor, node_id: &str) -> bool {
    match agent_mission(actor) {
        None => true,
        Some(mission_id) => canonical_node_mission(state, node_id) == Some(mission_id),
    }
}

pub fn agent_can_see_thread(state: &DaemonState, actor: &Actor, thread_id: &str) -> bool {
    match &actor.kind {
        ActorKind::Owner | ActorKind::Device => true,
        ActorKind::Agent { .. } => canonical_thread_agent(state, thread_id)
            .is_some_and(|owner| agent_can_see_agent(state, actor, owner)),
    }
}

pub fn agent_can_see_lease_holder(state: &DaemonState, actor: &Actor, holder_id: &str) -> bool {
    match &actor.kind {
        ActorKind::Owner | ActorKind::Device => true,
        ActorKind::Agent {
            agent_id,
            role_key,
            mission_id,
            ..
        } => CanonicalRole::parse(role_key)
            .filter(|role| role.has_tool(BuiltInTool::LeaseManage))
            .is_some_and(|role| {
                holder_authorized_for_agent(state, role, agent_id, mission_id, holder_id)
            }),
    }
}

fn mission_from_identifier<'a>(state: &'a DaemonState, identifier: &'a str) -> Option<&'a str> {
    if identifier.is_empty() {
        return None;
    }
    if let Some(agent_id) = identifier.strip_prefix("agent:") {
        return canonical_agent_mission(state, agent_id);
    }
    if let Some(mission_id) = identifier.strip_prefix("mission:") {
        return state.get::<v1::Mission>(mission_id).map(|_| mission_id);
    }
    canonical_agent_mission(state, identifier)
        .or_else(|| canonical_node_mission(state, identifier))
        .or_else(|| state.get::<v1::Mission>(identifier).map(|_| identifier))
        .or_else(|| {
            canonical_thread_agent(state, identifier)
                .and_then(|owner| canonical_agent_mission(state, owner))
        })
}

fn artifact_linked_to_mission(state: &DaemonState, mission_id: &str, artifact_id: &str) -> bool {
    if artifact_id.is_empty() {
        return false;
    }
    let mut matched = false;
    let mut record = |linked: Option<&str>| -> bool {
        match linked {
            Some(found) if found == mission_id => {
                matched = true;
                true
            }
            Some(_) => false,
            None => true,
        }
    };
    let artifact_ref = state
        .tables
        .artifacts
        .get(artifact_id)
        .and_then(|artifact| artifact.r#ref.as_ref());
    let matches_ref = |r: &Option<v1::Ref>| {
        r.as_ref().is_some_and(|v| {
            let kind_ok = matches!(v.kind.as_str(), "artifact" | "artifacts")
                || artifact_ref.is_some_and(|ar| !ar.kind.is_empty() && v.kind == ar.kind);
            let env_ok = match artifact_ref {
                Some(ar) if !ar.environment_id.is_empty() && !v.environment_id.is_empty() => {
                    v.environment_id == ar.environment_id
                }
                _ => true,
            };
            kind_ok && env_ok && v.kind != STAGED_BATCH_KIND && v.id == artifact_id
        })
    };

    for ms in state.tables.milestones.values() {
        if matches_ref(&ms.evidence_ref)
            && !record(canonical_node_mission(state, &ms.boundary_node_id))
        {
            return false;
        }
    }
    for ms in state.tables.tree_milestones.values() {
        if matches_ref(&ms.evidence_ref)
            && !record(canonical_agent_mission(state, &ms.root_agent_id))
        {
            return false;
        }
    }
    for item in state.tables.transcript.values() {
        let linked_here = match item.body.as_ref() {
            Some(v1::transcript_item::Body::Text(text)) => matches_ref(&text.continuation_ref),
            Some(v1::transcript_item::Body::Tool(tool)) => matches_ref(&tool.detail_ref),
            Some(v1::transcript_item::Body::Handoff(handoff)) => matches_ref(&handoff.artifact_ref),
            _ => false,
        };
        if linked_here {
            let thread_mission = canonical_thread_agent(state, &item.thread_id)
                .and_then(|owner| canonical_agent_mission(state, owner));
            if !record(thread_mission) {
                return false;
            }
        }
    }
    for pin in state.tables.pins.values() {
        if matches_ref(&pin.checkpoint_ref)
            && !record(canonical_agent_mission(state, &pin.agent_id))
        {
            return false;
        }
    }
    for handoff in state.tables.handoffs.values() {
        if matches_ref(&handoff.checkpoint_ref)
            && !record((!handoff.mission_id.is_empty()).then_some(handoff.mission_id.as_str()))
        {
            return false;
        }
    }
    for req in state.tables.requests.values() {
        let linked_here = matches!(
            req.body.as_ref(),
            Some(v1::owner_request::Body::Approval(approval)) if matches_ref(&approval.detail_ref)
        );
        if linked_here {
            let req_mission = canonical_agent_mission(state, &req.source_id)
                .or_else(|| non_empty(req.source_mission_id.as_ref()));
            if !record(req_mission) {
                return false;
            }
        }
    }
    for meta in state.internal.nodes.values() {
        if meta
            .attestation
            .as_ref()
            .and_then(|att| att.artifact_ref.as_deref())
            == Some(artifact_id)
            && !record((!meta.mission_id.is_empty()).then_some(meta.mission_id.as_str()))
        {
            return false;
        }
    }
    matched
}

pub(crate) fn artifact_readable_by_mission(
    state: &DaemonState,
    mission_id: &str,
    agent_id: &str,
    artifact: &v1::Artifact,
) -> bool {
    if !agent_id.is_empty() && artifact.author_id == agent_id {
        return true;
    }
    if !artifact.author_id.is_empty() && !matches!(artifact.author_id.as_str(), "owner" | "host") {
        return mission_from_identifier(state, &artifact.author_id) == Some(mission_id);
    }
    let artifact_id = ref_id(&artifact.r#ref);
    artifact_linked_to_mission(state, mission_id, &artifact_id)
}

pub fn agent_can_see_artifact(state: &DaemonState, actor: &Actor, artifact: &v1::Artifact) -> bool {
    match &actor.kind {
        ActorKind::Owner | ActorKind::Device => true,
        ActorKind::Agent {
            agent_id,
            mission_id,
            ..
        } => artifact_readable_by_mission(state, mission_id, agent_id, artifact),
    }
}

pub fn agent_can_see_stage(state: &DaemonState, actor: &Actor, stage: &v1::Stage) -> bool {
    let Some(mission_id) = agent_mission(actor) else {
        return true;
    };
    let Some(owner) = stage.owner.as_ref() else {
        return false;
    };
    match owner.kind.as_str() {
        "missions" => owner.id == mission_id,
        "agents" => agent_can_see_agent(state, actor, &owner.id),
        "plan_nodes" => agent_can_see_node(state, actor, &owner.id),
        _ => false,
    }
}

pub fn agent_can_see_stage_check(
    state: &DaemonState,
    actor: &Actor,
    check: &v1::StageCheck,
) -> bool {
    if agent_mission(actor).is_none() {
        return true;
    }
    state
        .get::<v1::Stage>(&check.stage_id)
        .is_some_and(|stage| agent_can_see_stage(state, actor, stage))
}

pub fn agent_can_see_pr(state: &DaemonState, actor: &Actor, pr: &v1::PullRequest) -> bool {
    let Some(mission_id) = agent_mission(actor) else {
        return true;
    };
    !pr.lane_id.is_empty() && canonical_node_mission(state, &pr.lane_id) == Some(mission_id)
}

pub fn agent_can_see_pr_id(state: &DaemonState, actor: &Actor, pr_id: &str) -> bool {
    if agent_mission(actor).is_none() {
        return true;
    }
    state
        .get::<v1::PullRequest>(pr_id)
        .is_some_and(|pr| agent_can_see_pr(state, actor, pr))
}

pub fn agent_can_see_watcher(state: &DaemonState, actor: &Actor, watcher: &v1::Watcher) -> bool {
    match &actor.kind {
        ActorKind::Owner | ActorKind::Device => true,
        ActorKind::Agent {
            agent_id,
            role_key,
            mission_id,
            ..
        } => match CanonicalRole::parse(role_key) {
            Some(CanonicalRole::Watcher) => watcher.root_id == *agent_id,
            Some(CanonicalRole::Root) => {
                canonical_agent_mission(state, &watcher.root_id) == Some(mission_id.as_str())
            }
            _ => false,
        },
    }
}

pub fn agent_can_see_watcher_run(state: &DaemonState, actor: &Actor, run: &v1::WatcherRun) -> bool {
    if agent_mission(actor).is_none() {
        return true;
    }
    state
        .get::<v1::Watcher>(&run.watcher_id)
        .is_some_and(|watcher| agent_can_see_watcher(state, actor, watcher))
}

pub fn agent_can_see_edge(state: &DaemonState, actor: &Actor, edge: &v1::Edge) -> bool {
    let Some(mission_id) = agent_mission(actor) else {
        return true;
    };
    let other_mission =
        |nid: &str| canonical_node_mission(state, nid).is_some_and(|found| found != mission_id);
    if other_mission(&edge.dependent_id) || other_mission(&edge.prerequisite_id) {
        return false;
    }
    agent_can_see_node(state, actor, &edge.dependent_id)
        || agent_can_see_node(state, actor, &edge.prerequisite_id)
}

pub fn agent_can_see_structural_change(
    state: &DaemonState,
    actor: &Actor,
    change: &v1::StructuralChange,
) -> bool {
    let Some(mission_id) = agent_mission(actor) else {
        return true;
    };
    let Some(sub) = change.subject.as_ref() else {
        return false;
    };
    match sub.kind.as_str() {
        "plan_nodes" => agent_can_see_node(state, actor, &sub.id),
        "missions" => sub.id == mission_id,
        "agents" => agent_can_see_agent(state, actor, &sub.id),
        _ => false,
    }
}

pub fn agent_can_see_search_hit(state: &DaemonState, actor: &Actor, hit: &v1::SearchHit) -> bool {
    let ActorKind::Agent {
        role_key,
        mission_id,
        ..
    } = &actor.kind
    else {
        return true;
    };
    let Some(r) = hit.r#ref.as_ref() else {
        return false;
    };
    match r.kind.as_str() {
        "missions" => r.id == *mission_id,
        "agents" => agent_can_see_agent(state, actor, &r.id),
        "plan_nodes" => agent_can_see_node(state, actor, &r.id),
        "findings" => state
            .get::<v1::Finding>(&r.id)
            .is_some_and(|f| agent_can_see_node(state, actor, &f.lane_id)),
        "prs" => {
            CanonicalRole::parse(role_key).is_some_and(|role| role.has_tool(BuiltInTool::PrManage))
                && state
                    .get::<v1::PullRequest>(&r.id)
                    .is_some_and(|pr| agent_can_see_pr(state, actor, pr))
        }
        "stages" => state
            .get::<v1::Stage>(&r.id)
            .is_some_and(|st| agent_can_see_stage(state, actor, st)),
        _ => false,
    }
}

pub fn contract_in_mission(actor: &Actor, contract: &v1::Contract) -> bool {
    match agent_mission(actor) {
        None => true,
        Some(mission_id) => contract.mission_id == mission_id,
    }
}

pub fn chunk_readable(state: &DaemonState, actor: &Actor, chunk: &v1::Chunk) -> bool {
    if agent_mission(actor).is_none() {
        return true;
    }
    let id = ref_id(&chunk.r#ref);
    let source_id = id.split('/').next().unwrap_or(id.as_str());
    state
        .get::<v1::Artifact>(source_id)
        .is_some_and(|artifact| agent_can_see_artifact(state, actor, artifact))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_role_tool_counts_match_spec() {
        let expected = [
            (CanonicalRole::Root, 20),
            (CanonicalRole::Lead, 19),
            (CanonicalRole::Implementer, 8),
            (CanonicalRole::HighReasoningImplementer, 9),
            (CanonicalRole::Fanout, 10),
            (CanonicalRole::Researcher, 6),
            (CanonicalRole::Reviewer, 9),
            (CanonicalRole::SpecReviewer, 7),
            (CanonicalRole::Tester, 9),
            (CanonicalRole::Watcher, 7),
        ];
        for (role, count) in expected {
            assert_eq!(
                role.allowed_tools().len(),
                count,
                "role {} tool count",
                role.as_str()
            );
        }
        assert_eq!(
            CanonicalRole::parse("coordinator"),
            Some(CanonicalRole::Root)
        );
        assert_eq!(
            CanonicalRole::parse("worker"),
            Some(CanonicalRole::Implementer)
        );
        assert_eq!(CanonicalRole::parse("unknown"), None);
    }

    #[test]
    fn parse_agent_bearer_validates_format() {
        assert_eq!(
            parse_agent_bearer("akort-agent:tok-1:deadbeef0123"),
            Some(("tok-1", "deadbeef0123"))
        );
        assert_eq!(parse_agent_bearer("akort-agent::deadbeef"), None);
        assert_eq!(parse_agent_bearer("akort-agent:tok-1:"), None);
        assert_eq!(parse_agent_bearer("akort-agent:tok-1:not-hex!"), None);
        assert_eq!(parse_agent_bearer("akort-agent:tok-1:aa:bb"), None);
        assert_eq!(parse_agent_bearer("other:tok-1:deadbeef"), None);
    }
}
