//! Per-tool dispatch handlers for built-in MCP tools.

use super::*;
use crate::mcp::catalog::{Access, McpTool};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ActionSpec {
    pub name: &'static str,
    pub mutating: bool,
    /// Only `Access::Full` callers may run it (e.g. triage, root-only plan deltas).
    pub full_only: bool,
}

const fn read_action(name: &'static str) -> ActionSpec {
    ActionSpec {
        name,
        mutating: false,
        full_only: false,
    }
}

const fn write_action(name: &'static str) -> ActionSpec {
    ActionSpec {
        name,
        mutating: true,
        full_only: false,
    }
}

const fn full_read_action(name: &'static str) -> ActionSpec {
    ActionSpec {
        name,
        mutating: false,
        full_only: true,
    }
}

const fn full_action(name: &'static str) -> ActionSpec {
    ActionSpec {
        name,
        mutating: true,
        full_only: true,
    }
}

const PLAN_ACTIONS: &[ActionSpec] = &[
    read_action("list_nodes"),
    read_action("list_edges"),
    read_action("list_findings"),
    read_action("list_file_locks"),
    read_action("list_milestones"),
    read_action("get_lane_gate"),
    read_action("lane_inspect"),
    write_action("edit_node"),
    write_action("run_ready"),
    full_action("review_delta"),
    full_action("compact_plan"),
];
const SCOPE_ACTIONS: &[ActionSpec] = &[
    read_action("get"),
    read_action("check_criteria"),
    write_action("update"),
];
const DOCS_ACTIONS: &[ActionSpec] = &[
    read_action("index"),
    read_action("for_files"),
    read_action("search"),
    read_action("read"),
    full_read_action("list_stale"),
    write_action("upsert"),
    write_action("mark_verified"),
];
const WAVE_ACTIONS: &[ActionSpec] = &[
    read_action("list"),
    read_action("list_members"),
    write_action("open"),
    write_action("seal"),
];
const AGENT_CONTROL_ACTIONS: &[ActionSpec] = &[
    write_action("send"),
    write_action("queue"),
    write_action("steer"),
    write_action("resume"),
    write_action("restart"),
    write_action("stop"),
    write_action("stop_subtree"),
    write_action("pause_tree"),
    write_action("resume_tree"),
    full_action("stop_all"),
];
const SUBTREE_ACTIONS: &[ActionSpec] = &[read_action("subtree"), read_action("ancestors")];
const FILE_GRANT_ACTIONS: &[ActionSpec] = &[write_action("grant"), write_action("release")];
const CONTRACT_ACTIONS: &[ActionSpec] = &[read_action("list"), write_action("publish")];
const LEASE_ACTIONS: &[ActionSpec] = &[
    read_action("list"),
    write_action("acquire"),
    write_action("release"),
    write_action("cancel_wait"),
];
const LANE_VERIFY_ACTIONS: &[ActionSpec] =
    &[read_action("get_attestation"), write_action("verify")];
const FINDING_ACTIONS: &[ActionSpec] = &[write_action("update"), full_action("triage")];
const LANE_COMPLETE_ACTIONS: &[ActionSpec] = &[
    write_action("mark_done"),
    write_action("land_lane"),
    write_action("retry_landing"),
];
const PR_ACTIONS: &[ActionSpec] = &[
    read_action("list_prs"),
    read_action("list_checks"),
    read_action("list_threads"),
    write_action("reply"),
    write_action("resolve_thread"),
];

/// The `action` enum of each merged tool; `None` for single-purpose mutating tools.
pub(super) const fn tool_actions(tool: McpTool) -> Option<&'static [ActionSpec]> {
    match tool {
        McpTool::PlanManage => Some(PLAN_ACTIONS),
        McpTool::ScopeManage => Some(SCOPE_ACTIONS),
        McpTool::Docs => Some(DOCS_ACTIONS),
        McpTool::WaveManage => Some(WAVE_ACTIONS),
        McpTool::AgentControl => Some(AGENT_CONTROL_ACTIONS),
        McpTool::SubtreeRead => Some(SUBTREE_ACTIONS),
        McpTool::FileGrant => Some(FILE_GRANT_ACTIONS),
        McpTool::ContractManage => Some(CONTRACT_ACTIONS),
        McpTool::LeaseManage => Some(LEASE_ACTIONS),
        McpTool::LaneVerify => Some(LANE_VERIFY_ACTIONS),
        McpTool::FindingManage => Some(FINDING_ACTIONS),
        McpTool::LaneComplete => Some(LANE_COMPLETE_ACTIONS),
        McpTool::PrManage => Some(PR_ACTIONS),
        _ => None,
    }
}

const fn default_action(tool: McpTool) -> Option<&'static str> {
    match tool {
        McpTool::SubtreeRead => Some("subtree"),
        McpTool::LaneVerify => Some("verify"),
        _ => None,
    }
}

fn classify_call(tool: McpTool, args: &Map<String, Value>) -> Result<ActionSpec, McpError> {
    let Some(table) = tool_actions(tool) else {
        return Ok(write_action(tool.name()));
    };
    let action = opt_str(args, "action")?
        .filter(|a| !a.is_empty())
        .or(default_action(tool))
        .ok_or_else(|| McpError::InvalidArgument("action is required".into()))?;
    table
        .iter()
        .find(|spec| spec.name == action)
        .copied()
        .ok_or_else(|| {
            McpError::InvalidArgument(format!("unknown {} action {action:?}", tool.name()))
        })
}

fn enforce_access(tool: McpTool, access: Access, spec: ActionSpec) -> Result<(), McpError> {
    let denied = match access {
        Access::ReadOnly | Access::ReadOnlyGrantable => spec.mutating || spec.full_only,
        other => spec.full_only && other != Access::Full,
    };
    if denied {
        return Err(McpError::PermissionDenied(format!(
            "{} action {:?} is not permitted under {access:?} access",
            tool.name(),
            spec.name
        )));
    }
    Ok(())
}

fn without(args: &Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    let mut out = args.clone();
    for key in keys {
        out.remove(*key);
    }
    out
}

/// Entry points whose backend stays `not_served` until Wave 3C; they fail before any service call.
pub(super) fn is_wave3c_gated(tool: McpTool, action: &str) -> bool {
    match tool {
        McpTool::StageUpdate | McpTool::AskParent | McpTool::Escalate | McpTool::WatcherNotify => {
            true
        }
        McpTool::PlanManage => action == "review_delta",
        McpTool::ContractManage => action == "publish",
        McpTool::WaveManage => matches!(action, "open" | "seal"),
        _ => false,
    }
}

/// Validated entry points call this just before their service call.
fn require_served(tool: McpTool, action: &str) -> Result<(), McpError> {
    if is_wave3c_gated(tool, action) {
        return Err(wave3c_error(tool, action));
    }
    Ok(())
}

fn wave3c_error(tool: McpTool, action: &str) -> McpError {
    let name = tool.name();
    let label = if tool_actions(tool).is_some() {
        format!("{name}/{action}")
    } else {
        name.to_owned()
    };
    McpError::Unsupported(format!("{label} is not available until Wave 3C"))
}

/// Whether a caller with `access` may run `action` of `tool` through `dispatch_mcp_tool`.
pub(super) fn action_permitted(tool: McpTool, access: Access, action: Option<&str>) -> bool {
    let spec = match tool_actions(tool) {
        None => write_action(tool.name()),
        Some(table) => {
            let Some(name) = action.or(default_action(tool)) else {
                return false;
            };
            let Some(spec) = table.iter().find(|spec| spec.name == name) else {
                return false;
            };
            *spec
        }
    };
    !is_wave3c_gated(tool, spec.name) && enforce_access(tool, access, spec).is_ok()
}

/// Spawn rejections and failed receipts carry `phase`; routers use this to set `isError`.
pub(super) fn payload_is_error(payload: &Value) -> bool {
    matches!(
        payload.get("phase").and_then(Value::as_str),
        Some("rejected" | "failed")
    )
}

pub(super) async fn dispatch_mcp_tool(
    daemon: &AkortDaemon,
    actor: &Actor,
    tool: McpTool,
    access: Access,
    args: &Value,
) -> Result<Value, McpError> {
    let args = require_args_object(args.clone())?;
    let spec = classify_call(tool, &args)?;
    enforce_access(tool, access, spec)?;
    let request_id = resolve_request_id(&args)?;
    let read_args = without(&args, &["action", "client_request_id"]);
    let command_args = without(&args, &["action"]);
    let (payload, _) = match tool {
        McpTool::StageUpdate => dispatch_stage_update(daemon, actor, &args, &request_id).await?,
        McpTool::TodoUpdate => dispatch_todo_update(daemon, actor, &args, &request_id).await?,
        McpTool::AskParent => dispatch_ask_parent(daemon, actor, &args, &request_id).await?,
        McpTool::Escalate => dispatch_escalate(daemon, actor, &args, &request_id).await?,
        McpTool::SpawnCoordinator
        | McpTool::SpawnLead
        | McpTool::Implement
        | McpTool::Fanout
        | McpTool::Research
        | McpTool::Spec
        | McpTool::RequestSpecReview
        | McpTool::RequestReview
        | McpTool::RunTests => {
            super::actions::dispatch_spawn_action(daemon, actor, tool, &args, &request_id).await?
        }
        McpTool::WaveManage => dispatch_wave_manage(daemon, actor, &args).await?,
        McpTool::AgentControl => dispatch_agent_control(daemon, actor, &args, &request_id).await?,
        McpTool::SubtreeRead => {
            let mut forwarded = read_args;
            forwarded.insert("action".into(), json!(spec.name));
            dispatch_subtree_read(daemon, actor, &forwarded).await?
        }
        McpTool::WatcherSet => dispatch_watcher_set(daemon, actor, &args, &request_id).await?,
        McpTool::WatcherNotify => dispatch_watcher_notify(&args)?,
        McpTool::PlanManage => {
            dispatch_plan_manage(daemon, actor, spec.name, &args, &request_id).await?
        }
        McpTool::ScopeManage | McpTool::Docs => {
            return Err(McpError::Unsupported(format!(
                "{} is available in Wave 3C (migration 0008)",
                tool.name()
            )));
        }
        McpTool::FileGrant => dispatch_file_grant(daemon, actor, &args, &request_id).await?,
        McpTool::ContractManage => match spec.name {
            "list" => dispatch_contract_read(daemon, actor, &read_args).await?,
            _ => dispatch_contract_publish(daemon, actor, &command_args, &request_id).await?,
        },
        McpTool::LeaseManage => dispatch_lease_manage(daemon, actor, &args, &request_id).await?,
        McpTool::LaneVerify => {
            let mut forwarded = args.clone();
            forwarded.insert("action".into(), json!(spec.name));
            dispatch_lane_verify(daemon, actor, &forwarded, &request_id).await?
        }
        McpTool::ReviewSubmit => dispatch_review_submit(daemon, actor, &args, &request_id).await?,
        McpTool::FindingManage => match spec.name {
            "triage" => dispatch_finding_triage(daemon, actor, &command_args, &request_id).await?,
            _ => dispatch_finding_update(daemon, actor, &command_args, &request_id).await?,
        },
        McpTool::LaneComplete => dispatch_lane_complete(daemon, actor, &args, &request_id).await?,
        McpTool::PrManage => dispatch_pr_manage(daemon, actor, &args, &request_id).await?,
    };
    Ok(payload)
}

async fn dispatch_plan_manage(
    daemon: &AkortDaemon,
    actor: &Actor,
    action: &str,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    let view = match action {
        "list_nodes" => Some("nodes"),
        "list_edges" => Some("edges"),
        "list_findings" => Some("findings"),
        "list_file_locks" => Some("file_locks"),
        "list_milestones" => Some("milestones"),
        "get_lane_gate" => Some("lane_gate"),
        _ => None,
    };
    if let Some(view) = view {
        let mut forwarded = without(args, &["action", "client_request_id"]);
        forwarded.insert("view".into(), json!(view));
        return dispatch_plan_read(daemon, actor, &forwarded).await;
    }
    match action {
        "lane_inspect" => plan_lane_inspect(daemon, actor, args).await,
        "compact_plan" => {
            dispatch_plan_compact(daemon, actor, &without(args, &["action"]), request_id).await
        }
        _ => dispatch_plan_edit(daemon, actor, args, request_id).await,
    }
}

/// Compact lane state for leads: gate, review, verification and finding counts. There is no diffstat source in daemon state yet, so `diffstat` is always null.
async fn plan_lane_inspect(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &["action", "node_id", "mission_id", "client_request_id"],
    )?;
    let node_id = req_str(args, "node_id")?.to_owned();
    let mission_id = opt_str(args, "mission_id")?.map(str::to_owned);
    let env_id = daemon.environment_id().to_owned();
    let target = default_target(
        daemon,
        actor,
        mission_id.as_deref(),
        Some(&node_id),
        None,
        None,
        None,
    );
    let scope = ReadScope::Plan {
        mission_id,
        node_id: Some(node_id.clone()),
    };
    let payload = daemon
        .read_visible(actor, scope, move |state, viewer| {
            let node = state
                .get::<v1::PlanNode>(&node_id)
                .filter(|_| authz::agent_can_see_node(state, viewer, &node_id))?;
            let gate = plan_engine::lane_gate(state, &env_id, &target)?;
            let meta = state.internal.nodes.get(&node_id);
            let mut reasons: Vec<String> = gate
                .blockers_ref
                .as_ref()
                .map(|bref| plan_engine::blockers_for(state, &env_id, bref))
                .unwrap_or_default()
                .into_iter()
                .map(|b| b.reason_code)
                .collect();
            reasons.sort();
            reasons.dedup();
            let (mut open, mut resolved, mut deferred, mut p0_open) = (0u32, 0u32, 0u32, 0u32);
            for finding in state
                .tables
                .findings
                .values()
                .filter(|f| f.lane_id == node_id)
            {
                match finding_state_label(finding.state) {
                    Some("resolved") => resolved += 1,
                    Some("deferred") => deferred += 1,
                    _ => {
                        open += 1;
                        p0_open += u32::from(severity_label(finding.severity) == Some("p0"));
                    }
                }
            }
            Some(json!({
                "node_id": node_id,
                "revision": node.revision,
                "title": node.title,
                "done": meta.is_some_and(|m| m.done),
                "running": meta.is_some_and(|m| m.running),
                "diffstat": null,
                "verification": meta.and_then(|m| m.attestation.as_ref()).map(|a| json!({
                    "head_sha": a.head_sha,
                    "passed": a.passed,
                    "evidence_revision": a.evidence_revision,
                })),
                "review": {
                    "verdict": verdict_label(node.verdict),
                    "reviewed_sha": node.reviewed_sha,
                    "review_count": node.review_count,
                    "review_slot_id": node.review_slot_id,
                },
                "gate": {
                    "eligible": gate.eligible,
                    "head_sha": gate.head_sha,
                    "blocker_count": gate.blocker_count,
                    "blocker_reasons": reasons,
                },
                "findings": {
                    "open": open,
                    "p0_open": p0_open,
                    "untriaged": plan_engine::untriaged(state, &node_id).len(),
                    "deferred": deferred,
                    "resolved": resolved,
                },
                "pr": plan_engine::lane_pr(state, &node_id).map(|pr| json!({
                    "pr_id": ref_id(&pr.r#ref),
                    "head_sha": pr.head_sha,
                    "unresolved_count": pr.unresolved_count,
                })),
            }))
        })
        .await?
        .ok_or_else(|| McpError::NotFound("lane not found".into()))?;
    Ok((payload, false))
}

pub(super) async fn dispatch_stage_update(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "check_id",
            "evidence_ref",
            "waive_reason",
            "expected_revision",
            "client_request_id",
        ],
    )?;
    let check_id = req_str(args, "check_id")?.to_owned();
    let evidence_ref = opt_ref(args, "evidence_ref")?;
    let waive_reason = opt_str(args, "waive_reason")?.map(str::to_owned);
    let expected_revision = opt_u64(args, "expected_revision")?.unwrap_or(0);
    require_served(McpTool::StageUpdate, "")?;
    let target = default_target(daemon, actor, None, None, None, None, Some(&check_id));
    let receipt = daemon
        .submit(
            actor,
            v1::UpdateStageRequest {
                meta: build_meta(request_id, actor, target, expected_revision),
                check_id,
                evidence_ref,
                waive_reason,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_todo_update(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "todo_id",
            "action",
            "expected_revision",
            "reason",
            "unblock_when",
            "client_request_id",
        ],
    )?;
    let todo_id = req_str(args, "todo_id")?.to_owned();
    let action = parse_todo_action(req_str(args, "action")?)?;
    let expected_revision = req_u64(args, "expected_revision")?;
    let reason = opt_str(args, "reason")?.map(str::to_owned);
    let unblock_when = opt_str(args, "unblock_when")?.map(str::to_owned);
    let target = default_target(daemon, actor, None, None, None, None, Some(&todo_id));
    let receipt = daemon
        .submit(
            actor,
            v1::UpdateTodoRequest {
                meta: build_meta(request_id, actor, target, expected_revision),
                todo_id,
                action: Some(action as i32),
                reason,
                unblock_when,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_ask_parent(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(args, &["context_ref", "client_request_id"])?;
    let context_ref = opt_ref(args, "context_ref")?;
    require_served(McpTool::AskParent, "")?;
    let self_agent = match &actor.kind {
        ActorKind::Agent { agent_id, .. } => Some(agent_id.as_str()),
        ActorKind::Owner | ActorKind::Device => None,
    };
    let target = default_target(daemon, actor, None, None, None, None, self_agent);
    let receipt = daemon
        .submit(
            actor,
            v1::AskParentRequest {
                meta: build_meta(request_id, actor, target, 0),
                context_ref,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_escalate(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(args, &["request_id", "entity_id", "client_request_id"])?;
    let escalate_request_id = req_str(args, "request_id")?.to_owned();
    let entity_id = opt_str(args, "entity_id")?;
    require_served(McpTool::Escalate, "")?;
    let target = default_target(daemon, actor, None, None, None, None, entity_id);
    let receipt = daemon
        .submit(
            actor,
            v1::EscalateRequest {
                meta: build_meta(request_id, actor, target, 0),
                request_id: escalate_request_id,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

/// Parses every supplied wave write field so malformed input is INVALID_ARGUMENT, not UNSUPPORTED.
fn validate_wave_write_args(args: &Map<String, Value>) -> Result<(), McpError> {
    if let Some(rule) = opt_str(args, "rule")? {
        match rule {
            "all" | "any" | "quorum" => {}
            other => {
                return Err(McpError::InvalidArgument(format!(
                    "unknown wave rule {other:?}"
                )));
            }
        }
    }
    if let Some(policy) = opt_str(args, "failure_policy")? {
        match policy {
            "fail_fast" | "wait_all_terminal" | "require_excuse" => {}
            other => {
                return Err(McpError::InvalidArgument(format!(
                    "unknown wave failure_policy {other:?}"
                )));
            }
        }
    }
    opt_u64(args, "expected_count")?;
    opt_u64(args, "expected_generation")?;
    Ok(())
}

pub(super) async fn dispatch_wave_manage(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "wave_id",
            "parent_id",
            "rule",
            "expected_count",
            "expected_generation",
            "failure_policy",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    let wave_id = opt_str(args, "wave_id")?.map(str::to_owned);
    let parent_id = opt_str(args, "parent_id")?.map(str::to_owned);
    match action {
        "list_members" => {
            let wid = wave_id
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::InvalidArgument("wave_id is required".into()))?;
            let wid_clone = wid.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::Waves {
                        parent_id: None,
                        wave_id: Some(wid),
                    },
                    move |state, viewer| {
                        let members: Vec<Value> = state
                            .tables
                            .agents
                            .iter()
                            .filter(|(_, agent)| {
                                agent.wave_id.as_deref() == Some(wid_clone.as_str())
                                    && authz::agent_can_see_wave_member(state, viewer, &wid_clone)
                            })
                            .map(|(id, agent)| {
                                json!({
                                    "agent_id": id,
                                    "wave_id": wid_clone,
                                    "state": agent_state_label(agent.state),
                                    "finished": matches!(
                                        crate::state::agent_state(agent),
                                        Some(v1::AgentState::Done)
                                    ),
                                })
                            })
                            .collect();
                        let wave = state.get::<v1::Wave>(&wid_clone).map(|w| {
                            json!({
                                "wave_id": wid_clone,
                                "parent_id": w.parent_id,
                                "generation": w.generation,
                                "finished_count": w.finished_count,
                                "required_count": w.required_count,
                                "sealed": w.sealed,
                                "woken": w.wake_receipt.is_some(),
                            })
                        });
                        json!({ "wave": wave, "members": members })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "list" => {
            let parent_filter = parent_id.clone();
            let wave_filter = wave_id.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::Waves { parent_id, wave_id },
                    move |state, viewer| {
                        let waves: Vec<Value> = state
                            .tables
                            .waves
                            .values()
                            .filter(|w| {
                                parent_filter.as_deref().is_none_or(|p| w.parent_id == p)
                                    && wave_filter
                                        .as_deref()
                                        .is_none_or(|id| ref_id(&w.r#ref) == id)
                                    && authz::agent_can_see_agent(state, viewer, &w.parent_id)
                            })
                            .map(|w| {
                                json!({
                                    "wave_id": ref_id(&w.r#ref),
                                    "parent_id": w.parent_id,
                                    "generation": w.generation,
                                    "finished_count": w.finished_count,
                                    "required_count": w.required_count,
                                    "sealed": w.sealed,
                                    "woken": w.wake_receipt.is_some(),
                                })
                            })
                            .collect();
                        json!({ "waves": waves })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "open" => {
            parent_id
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::InvalidArgument("parent_id is required".into()))?;
            validate_wave_write_args(args)?;
            Err(wave3c_error(McpTool::WaveManage, action))
        }
        "seal" => {
            wave_id
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::InvalidArgument("wave_id is required".into()))?;
            validate_wave_write_args(args)?;
            Err(wave3c_error(McpTool::WaveManage, action))
        }
        other => Err(McpError::InvalidArgument(format!(
            "unknown wave_manage action {other:?}"
        ))),
    }
}

pub(super) async fn dispatch_agent_control(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "agent_id",
            "thread_id",
            "turn_id",
            "message_ref",
            "checkpoint_ref",
            "scope_ref",
            "context_policy",
            "steer_method",
            "promote_item_id",
            "mission_id",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    let agent_id = opt_str(args, "agent_id")?;
    let thread_id = opt_str(args, "thread_id")?;
    let turn_id = opt_str(args, "turn_id")?;
    let mission_override = opt_str(args, "mission_id")?;
    let target = default_target(
        daemon,
        actor,
        mission_override,
        None,
        thread_id,
        turn_id,
        agent_id,
    );
    let meta = build_meta(request_id, actor, target, 0);
    let receipt = match action {
        "send" => {
            let message_ref = opt_ref(args, "message_ref")?
                .ok_or_else(|| McpError::InvalidArgument("message_ref is required".into()))?;
            daemon
                .submit(
                    actor,
                    v1::SendRequest {
                        meta,
                        message_ref: Some(message_ref),
                    },
                )
                .await?
        }
        "queue" => {
            let message_ref = opt_ref(args, "message_ref")?
                .ok_or_else(|| McpError::InvalidArgument("message_ref is required".into()))?;
            daemon
                .submit(
                    actor,
                    v1::QueueRequest {
                        meta,
                        message_ref: Some(message_ref),
                    },
                )
                .await?
        }
        "steer" => {
            let method = opt_str(args, "steer_method")?
                .map(parse_steer_method)
                .transpose()?
                .unwrap_or(v1::SteerMethod::SendNow);
            let message_ref = opt_ref(args, "message_ref")?;
            let promote_item_id = opt_str(args, "promote_item_id")?.map(str::to_owned);
            daemon
                .submit(
                    actor,
                    v1::SteerRequest {
                        meta,
                        turn_id: turn_id.unwrap_or_default().to_owned(),
                        method: Some(method as i32),
                        message_ref,
                        promote_item_id,
                    },
                )
                .await?
        }
        "resume" => {
            let checkpoint_ref = opt_ref(args, "checkpoint_ref")?;
            daemon
                .submit(
                    actor,
                    v1::ResumeAgentRequest {
                        meta,
                        checkpoint_ref,
                    },
                )
                .await?
        }
        "restart" => {
            let policy = opt_str(args, "context_policy")?
                .map(parse_context_policy)
                .transpose()?
                .unwrap_or(v1::ContextPolicy::Compact);
            daemon
                .submit(
                    actor,
                    v1::RestartAgentRequest {
                        meta,
                        context_policy: Some(policy as i32),
                    },
                )
                .await?
        }
        "stop" => {
            daemon
                .submit(
                    actor,
                    v1::StopAgentRequest {
                        meta,
                        turn_id: turn_id.unwrap_or_default().to_owned(),
                    },
                )
                .await?
        }
        "stop_subtree" => {
            let scope_ref = opt_ref(args, "scope_ref")?;
            daemon
                .submit(actor, v1::StopSubtreeRequest { meta, scope_ref })
                .await?
        }
        "stop_all" => {
            let scope_ref = opt_ref(args, "scope_ref")?;
            daemon
                .submit(actor, v1::StopAllRequest { meta, scope_ref })
                .await?
        }
        "pause_tree" => daemon.submit(actor, v1::PauseTreeRequest { meta }).await?,
        "resume_tree" => daemon.submit(actor, v1::ResumeTreeRequest { meta }).await?,
        other => {
            return Err(McpError::InvalidArgument(format!(
                "unknown agent_control action {other:?}"
            )));
        }
    };
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_subtree_read(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &["action", "root_id", "agent_id", "min_depth", "max_depth"],
    )?;
    let action = opt_str(args, "action")?.unwrap_or("subtree");
    let default_self = match &actor.kind {
        ActorKind::Agent { agent_id, .. } => Some(agent_id.as_str()),
        ActorKind::Owner | ActorKind::Device => None,
    };
    match action {
        "subtree" => {
            let root_id = opt_str(args, "root_id")?
                .or(default_self)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::InvalidArgument("root_id is required".into()))?
                .to_owned();
            let min_depth = opt_u32(args, "min_depth")?.unwrap_or(0);
            let max_depth = opt_u32(args, "max_depth")?.unwrap_or(0);
            let root_for_read = root_id.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::Subtree { root_id },
                    move |state, viewer| {
                        let mut rows: Vec<(u32, u64, String, Value)> =
                            mission::descendants(state, &root_for_read)
                                .into_iter()
                                .filter(|(_, depth)| {
                                    *depth >= min_depth && (max_depth == 0 || *depth <= max_depth)
                                })
                                .filter(|(id, _)| authz::agent_can_see_agent(state, viewer, id))
                                .filter_map(|(id, depth)| {
                                    let ordinal = state
                                        .internal
                                        .agents
                                        .get(&id)
                                        .map(|m| m.ordinal)
                                        .unwrap_or(0);
                                    state.get::<v1::Agent>(&id).map(|agent| {
                                        (depth, ordinal, id, serialize_agent(agent, Some(depth)))
                                    })
                                })
                                .collect();
                        rows.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
                        let agents: Vec<Value> = rows.into_iter().map(|(_, _, _, v)| v).collect();
                        json!({ "root_id": root_for_read, "agents": agents })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "ancestors" => {
            let agent_id = opt_str(args, "agent_id")?
                .or(default_self)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::InvalidArgument("agent_id is required".into()))?
                .to_owned();
            let target_agent = agent_id.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::Ancestors { agent_id },
                    move |state, viewer| {
                        let mut ancestors = Vec::new();
                        let mut cursor = state
                            .get::<v1::Agent>(&target_agent)
                            .and_then(|a| a.parent_id.clone());
                        let mut depth = 0u32;
                        while let Some(parent_id) = cursor {
                            let Some(parent) = state.get::<v1::Agent>(&parent_id) else {
                                break;
                            };
                            depth += 1;
                            if authz::agent_can_see_agent(state, viewer, &parent_id) {
                                ancestors.push(serialize_agent(parent, Some(depth)));
                            }
                            cursor = parent.parent_id.clone();
                            if depth > 10_000 {
                                break;
                            }
                        }
                        json!({ "agent_id": target_agent, "ancestors": ancestors })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        other => Err(McpError::InvalidArgument(format!(
            "unknown subtree_read action {other:?}"
        ))),
    }
}

pub(super) async fn dispatch_watcher_set(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &["action", "watcher_id", "rule_ref", "client_request_id"],
    )?;
    let action = parse_watcher_action(req_str(args, "action")?)?;
    let watcher_id = opt_str(args, "watcher_id")?;
    let rule_ref = opt_ref(args, "rule_ref")?;
    let target = default_target(daemon, actor, None, None, None, None, watcher_id);
    let receipt = daemon
        .submit(
            actor,
            v1::SetWatcherRequest {
                meta: build_meta(request_id, actor, target, 0),
                rule_ref,
                action: Some(action as i32),
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

fn dispatch_watcher_notify(args: &Map<String, Value>) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "watcher_id",
            "watcher_generation",
            "trigger_key",
            "notification_idempotency_key",
            "result_ref",
            "client_request_id",
        ],
    )?;
    req_str(args, "watcher_id")?;
    req_u64(args, "watcher_generation")?;
    req_str(args, "trigger_key")?;
    opt_str(args, "notification_idempotency_key")?;
    opt_ref(args, "result_ref")?;
    Err(wave3c_error(McpTool::WatcherNotify, "notify"))
}

pub(super) async fn dispatch_plan_read(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(args, &["view", "mission_id", "node_id", "repo_id"])?;
    let view = req_str(args, "view")?;
    let mission_id = opt_str(args, "mission_id")?.map(str::to_owned);
    let node_id = opt_str(args, "node_id")?.map(str::to_owned);
    let repo_id = opt_str(args, "repo_id")?.map(str::to_owned);
    let env_id = daemon.environment_id().to_owned();
    let scope = ReadScope::Plan {
        mission_id: mission_id.clone(),
        node_id: node_id.clone(),
    };
    let payload = match view {
        "nodes" => {
            daemon
                .read_visible(actor, scope, move |state, viewer| {
                    let rows: Vec<Value> = state
                        .tables
                        .plan_nodes
                        .values()
                        .filter(|node| {
                            mission_id.as_deref().is_none_or(|m| {
                                state
                                    .internal
                                    .nodes
                                    .get(&node.id)
                                    .is_some_and(|meta| meta.mission_id == m)
                            }) && node_id.as_deref().is_none_or(|nid| node.id == nid)
                                && authz::agent_can_see_node(state, viewer, &node.id)
                        })
                        .map(|node| serialize_node(state, node))
                        .collect();
                    json!({ "view": "nodes", "nodes": rows })
                })
                .await?
        }
        "edges" => {
            daemon
                .read_visible(actor, scope, move |state, viewer| {
                    let rows: Vec<Value> = state
                        .tables
                        .edges
                        .values()
                        .filter(|edge| {
                            authz::agent_can_see_edge(state, viewer, edge)
                                && node_id.as_deref().is_none_or(|nid| {
                                    edge.prerequisite_id == nid || edge.dependent_id == nid
                                })
                        })
                        .map(|edge| {
                            json!({
                                "edge_id": ref_id(&edge.r#ref),
                                "prerequisite_id": edge.prerequisite_id,
                                "dependent_id": edge.dependent_id,
                                "required_output": edge.required_output,
                            })
                        })
                        .collect();
                    json!({ "view": "edges", "edges": rows })
                })
                .await?
        }
        "findings" => {
            daemon
                .read_visible(actor, scope, move |state, viewer| {
                    let rows: Vec<Value> = state
                        .tables
                        .findings
                        .values()
                        .filter(|finding| {
                            node_id.as_deref().is_none_or(|lane| {
                                finding.lane_id == lane || finding.source_lane_id == lane
                            }) && authz::agent_can_see_node(state, viewer, &finding.lane_id)
                        })
                        .map(serialize_finding)
                        .collect();
                    json!({ "view": "findings", "findings": rows })
                })
                .await?
        }
        "lane_gate" => {
            let nid = node_id.clone().filter(|v| !v.is_empty()).ok_or_else(|| {
                McpError::InvalidArgument("node_id is required for lane_gate".into())
            })?;
            let target = default_target(
                daemon,
                actor,
                mission_id.as_deref(),
                Some(&nid),
                None,
                None,
                None,
            );
            let gate_json = daemon
                .read_authorized(actor, scope, move |state| {
                    let gate = plan_engine::lane_gate(state, &env_id, &target)?;
                    let blockers: Vec<Value> = gate
                        .blockers_ref
                        .as_ref()
                        .map(|bref| plan_engine::blockers_for(state, &env_id, bref))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|b| {
                            json!({
                                "blocker_id": ref_id(&b.r#ref),
                                "reason_code": b.reason_code,
                                "blocking": b.blocking.as_ref().map(JsonRef::from),
                            })
                        })
                        .collect();
                    Some(json!({
                        "view": "lane_gate",
                        "node_id": nid,
                        "eligible": gate.eligible,
                        "target_revision": gate.target_revision,
                        "head_sha": gate.head_sha,
                        "blocker_count": gate.blocker_count,
                        "blockers": blockers,
                    }))
                })
                .await?;
            gate_json.ok_or_else(|| McpError::NotFound("lane not found".into()))?
        }
        "file_locks" => {
            daemon
                .read_visible(actor, scope, move |state, viewer| {
                    let rows: Vec<Value> = state
                        .tables
                        .file_locks
                        .values()
                        .filter(|lock| {
                            repo_id.as_deref().is_none_or(|r| lock.repo_id == r)
                                && node_id.as_deref().is_none_or(|n| lock.holder_lane_id == n)
                                && authz::agent_can_see_node(state, viewer, &lock.holder_lane_id)
                        })
                        .map(|lock| {
                            json!({
                                "lock_id": ref_id(&lock.r#ref),
                                "repo_id": lock.repo_id,
                                "canonical_path": lock.canonical_path,
                                "holder_lane_id": lock.holder_lane_id,
                                "ownership_version": lock.ownership_version,
                                "grant_ref": lock.grant_ref.as_ref().map(JsonRef::from),
                            })
                        })
                        .collect();
                    json!({ "view": "file_locks", "file_locks": rows })
                })
                .await?
        }
        "milestones" => {
            daemon
                .read_visible(actor, scope, move |state, viewer| {
                    let rows: Vec<Value> = state
                        .tables
                        .milestones
                        .values()
                        .filter(|ms| authz::agent_can_see_node(state, viewer, &ms.boundary_node_id))
                        .map(|ms| {
                            json!({
                                "milestone_id": ref_id(&ms.r#ref),
                                "title": ms.title,
                                "boundary_node_id": ms.boundary_node_id,
                                "archived_count": ms.archived_count,
                                "live_blocker_count": ms.live_blocker_count,
                            })
                        })
                        .collect();
                    json!({ "view": "milestones", "milestones": rows })
                })
                .await?
        }
        other => {
            return Err(McpError::InvalidArgument(format!(
                "unknown plan_read view {other:?}"
            )));
        }
    };
    Ok((payload, false))
}

pub(super) async fn dispatch_plan_edit(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "node_id",
            "expected_revision",
            "patch_ref",
            "selection_ref",
            "structural_revision",
            "review_generation",
            "decision",
            "mission_id",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    let node_id = opt_str(args, "node_id")?;
    let mission_override = opt_str(args, "mission_id")?;
    let expected_revision = opt_u64(args, "expected_revision")?.unwrap_or(0);
    let target = default_target(daemon, actor, mission_override, node_id, None, None, None);
    let meta = build_meta(request_id, actor, target, expected_revision);
    let receipt = match action {
        "edit_node" => {
            let patch_ref = opt_ref(args, "patch_ref")?
                .ok_or_else(|| McpError::InvalidArgument("patch_ref is required".into()))?;
            daemon
                .submit(
                    actor,
                    v1::EditNodeRequest {
                        meta,
                        patch_ref: Some(patch_ref),
                    },
                )
                .await?
        }
        "run_ready" => {
            let selection_ref = opt_ref(args, "selection_ref")?;
            daemon
                .submit(
                    actor,
                    v1::RunReadyRequest {
                        meta,
                        selection_ref,
                    },
                )
                .await?
        }
        "review_delta" => {
            let structural_revision = req_u64(args, "structural_revision")?;
            let review_generation = req_u64(args, "review_generation")?;
            let decision = parse_delta_decision(req_str(args, "decision")?)?;
            require_served(McpTool::PlanManage, action)?;
            daemon
                .submit(
                    actor,
                    v1::ReviewDeltaRequest {
                        meta,
                        structural_revision,
                        review_generation,
                        decision: Some(decision as i32),
                    },
                )
                .await?
        }
        other => {
            return Err(McpError::InvalidArgument(format!(
                "unknown plan_edit action {other:?}"
            )));
        }
    };
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_plan_compact(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "milestone_id",
            "selection",
            "selection_ref",
            "mission_id",
            "client_request_id",
        ],
    )?;
    let milestone_id = req_str(args, "milestone_id")?.to_owned();
    let selection_ref = opt_ref(args, "selection_ref")?;
    let selection: Vec<v1::NodeRevisionPrecondition> = match args.get("selection") {
        None | Some(Value::Null) => Vec::new(),
        Some(raw) => {
            let parsed: Vec<CompactSelectionInput> = serde_json::from_value(raw.clone())
                .map_err(|err| McpError::InvalidArgument(format!("invalid selection: {err}")))?;
            parsed
                .into_iter()
                .map(|item| v1::NodeRevisionPrecondition {
                    node_id: item.node_id,
                    expected_revision: item.expected_revision,
                })
                .collect()
        }
    };
    let mission_override = opt_str(args, "mission_id")?;
    let target = default_target(daemon, actor, mission_override, None, None, None, None);
    let receipt = daemon
        .submit(
            actor,
            v1::CompactPlanRequest {
                meta: build_meta(request_id, actor, target, 0),
                milestone_id,
                selection,
                selection_ref,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_file_grant(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "node_id",
            "repo_id",
            "ownership_version",
            "paths",
            "batch_ref",
            "grant_ref",
            "expected_revision",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    let node_id = opt_str(args, "node_id")?;
    let expected_revision = opt_u64(args, "expected_revision")?.unwrap_or(0);
    let target = default_target(daemon, actor, None, node_id, None, None, None);
    let meta = build_meta(request_id, actor, target, expected_revision);
    let receipt = match action {
        "grant" => {
            let repo_id = req_str(args, "repo_id")?.to_owned();
            let ownership_version = opt_u64(args, "ownership_version")?.unwrap_or(0);
            let batch_ref = opt_ref(args, "batch_ref")?;
            let paths: Vec<String> = match args.get("paths") {
                None | Some(Value::Null) => Vec::new(),
                Some(raw) => serde_json::from_value(raw.clone())
                    .map_err(|err| McpError::InvalidArgument(format!("invalid paths: {err}")))?,
            };
            daemon
                .submit(
                    actor,
                    v1::GrantFilesRequest {
                        meta,
                        repo_id,
                        ownership_version,
                        paths,
                        batch_ref,
                    },
                )
                .await?
        }
        "release" => {
            let grant_ref = opt_ref(args, "grant_ref")?
                .ok_or_else(|| McpError::InvalidArgument("grant_ref is required".into()))?;
            let repo_id = opt_str(args, "repo_id")?.unwrap_or_default().to_owned();
            let ownership_version = opt_u64(args, "ownership_version")?.unwrap_or(0);
            daemon
                .submit(
                    actor,
                    v1::ReleaseFilesRequest {
                        meta,
                        grant_ref: Some(grant_ref),
                        repo_id,
                        ownership_version,
                    },
                )
                .await?
        }
        other => {
            return Err(McpError::InvalidArgument(format!(
                "unknown file_grant action {other:?}"
            )));
        }
    };
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_contract_read(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(args, &["mission_id", "name"])?;
    let mission_id = opt_str(args, "mission_id")?.map(str::to_owned);
    let name_filter = opt_str(args, "name")?.map(str::to_owned);
    let mission_filter = mission_id.clone();
    let payload = daemon
        .read_visible(
            actor,
            ReadScope::Contracts { mission_id },
            move |state, viewer| {
                let contracts: Vec<Value> = state
                    .tables
                    .contracts
                    .values()
                    .filter(|c| {
                        authz::contract_in_mission(viewer, c)
                            && mission_filter.as_deref().is_none_or(|m| c.mission_id == m)
                            && name_filter.as_deref().is_none_or(|n| c.name == n)
                    })
                    .map(|c| {
                        json!({
                            "contract_id": ref_id(&c.r#ref),
                            "name": c.name,
                            "version": c.version,
                            "mission_id": c.mission_id,
                            "publisher_node_id": c.publisher_node_id,
                            "signature_ref": c.signature_ref.as_ref().map(JsonRef::from),
                        })
                    })
                    .collect();
                json!({ "contracts": contracts })
            },
        )
        .await?;
    Ok((payload, false))
}

pub(super) async fn dispatch_contract_publish(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "node_id",
            "name",
            "expected_version",
            "signature_ref",
            "expected_revision",
            "client_request_id",
        ],
    )?;
    let node_id = req_str(args, "node_id")?;
    let name = req_str(args, "name")?.to_owned();
    let expected_version = req_u64(args, "expected_version")?;
    let signature_ref = opt_ref(args, "signature_ref")?
        .ok_or_else(|| McpError::InvalidArgument("signature_ref is required".into()))?;
    let expected_revision = opt_u64(args, "expected_revision")?.unwrap_or(0);
    require_served(McpTool::ContractManage, "publish")?;
    let target = default_target(daemon, actor, None, Some(node_id), None, None, None);
    let receipt = daemon
        .submit(
            actor,
            v1::PublishContractRequest {
                meta: build_meta(request_id, actor, target, expected_revision),
                signature_ref: Some(signature_ref),
                name,
                expected_version,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_lease_manage(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "resource_key",
            "holder_id",
            "slots",
            "lease_id",
            "fence",
            "waiter_id",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    match action {
        "list" => {
            let resource_key = opt_str(args, "resource_key")?.map(str::to_owned);
            let res_filter = resource_key.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::Leases { resource_key },
                    move |state, viewer| {
                        let leases: Vec<Value> = state
                            .tables
                            .leases
                            .values()
                            .filter(|l| {
                                res_filter.as_deref().is_none_or(|k| l.resource_key == k)
                                    && authz::agent_can_see_lease_holder(
                                        state,
                                        viewer,
                                        &l.holder_id,
                                    )
                            })
                            .map(|l| {
                                json!({
                                    "lease_id": ref_id(&l.r#ref),
                                    "resource_key": l.resource_key,
                                    "holder_id": l.holder_id,
                                    "slots": l.slots,
                                    "fence": l.fence,
                                    "revoking": l.revoking,
                                })
                            })
                            .collect();
                        let waiters: Vec<Value> = state
                            .tables
                            .waiters
                            .values()
                            .filter(|w| {
                                res_filter.as_deref().is_none_or(|k| w.resource_key == k)
                                    && authz::agent_can_see_lease_holder(
                                        state,
                                        viewer,
                                        &w.holder_id,
                                    )
                            })
                            .map(|w| {
                                json!({
                                    "waiter_id": ref_id(&w.r#ref),
                                    "resource_key": w.resource_key,
                                    "holder_id": w.holder_id,
                                    "slots": w.slots,
                                    "position": w.position,
                                })
                            })
                            .collect();
                        json!({ "leases": leases, "waiters": waiters })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "acquire" => {
            let resource_key = req_str(args, "resource_key")?.to_owned();
            let default_holder = match &actor.kind {
                ActorKind::Agent { agent_id, .. } => Some(agent_id.as_str()),
                ActorKind::Owner | ActorKind::Device => None,
            };
            let holder_id = opt_str(args, "holder_id")?
                .or(default_holder)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::InvalidArgument("holder_id is required".into()))?
                .to_owned();
            let slots = opt_u32(args, "slots")?.unwrap_or(1);
            let target = default_target(daemon, actor, None, None, None, None, Some(&holder_id));
            let receipt = daemon
                .submit(
                    actor,
                    v1::AcquireLeaseRequest {
                        meta: build_meta(request_id, actor, target, 0),
                        resource_key,
                        holder_id,
                        slots,
                        phase: None,
                        plan_node_id: String::new(),
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        "release" => {
            let lease_id = req_str(args, "lease_id")?.to_owned();
            let fence = opt_u64(args, "fence")?.unwrap_or(0);
            let target = default_target(daemon, actor, None, None, None, None, Some(&lease_id));
            let receipt = daemon
                .submit(
                    actor,
                    v1::ReleaseLeaseRequest {
                        meta: build_meta(request_id, actor, target, 0),
                        lease_id,
                        fence,
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        "cancel_wait" => {
            let waiter_id = req_str(args, "waiter_id")?.to_owned();
            let target = default_target(daemon, actor, None, None, None, None, Some(&waiter_id));
            let receipt = daemon
                .submit(
                    actor,
                    v1::CancelWaitRequest {
                        meta: build_meta(request_id, actor, target, 0),
                        waiter_id,
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        other => Err(McpError::InvalidArgument(format!(
            "unknown lease_manage action {other:?}"
        ))),
    }
}

pub(super) async fn dispatch_lane_verify(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "node_id",
            "baseline_ref",
            "head_sha",
            "client_request_id",
        ],
    )?;
    let node_id = req_str(args, "node_id")?;
    let action = opt_str(args, "action")?.unwrap_or("verify");
    match action {
        "get_attestation" => {
            let nid = node_id.to_owned();
            let payload = daemon
                .read_authorized(
                    actor,
                    ReadScope::Plan {
                        mission_id: None,
                        node_id: Some(nid.clone()),
                    },
                    move |state| {
                        let node = state.get::<v1::PlanNode>(&nid);
                        let att = state
                            .internal
                            .nodes
                            .get(&nid)
                            .and_then(|meta| meta.attestation.as_ref());
                        json!({
                            "node_id": nid,
                            "evidence_revision": node.map(|n| n.evidence_revision).unwrap_or(0),
                            "attestation": att,
                        })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "verify" => {
            let baseline_ref = opt_ref(args, "baseline_ref")?
                .ok_or_else(|| McpError::InvalidArgument("baseline_ref is required".into()))?;
            let head_sha = req_str(args, "head_sha")?.to_owned();
            let target = default_target(daemon, actor, None, Some(node_id), None, None, None);
            let receipt = daemon
                .submit(
                    actor,
                    v1::PlanVerifyLaneRequest {
                        meta: build_meta(request_id, actor, target, 0),
                        baseline_ref: Some(baseline_ref),
                        head_sha,
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        other => Err(McpError::InvalidArgument(format!(
            "unknown lane_verify action {other:?}"
        ))),
    }
}

pub(super) async fn dispatch_review_submit(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "node_id",
            "expected_revision",
            "reviewed_sha",
            "review_slot_id",
            "review_generation",
            "review_round",
            "verdict",
            "blocking_findings",
            "follow_ups",
            "batch_ref",
            "client_request_id",
        ],
    )?;
    let node_id = req_str(args, "node_id")?;
    let expected_revision = req_u64(args, "expected_revision")?;
    let reviewed_sha = req_str(args, "reviewed_sha")?.to_owned();
    let review_slot_id = req_str(args, "review_slot_id")?.to_owned();
    let review_generation = req_u64(args, "review_generation")?;
    let review_round = u32::try_from(req_u64(args, "review_round")?)
        .map_err(|_| McpError::InvalidArgument("review_round out of range".into()))?;
    let verdict = parse_verdict(req_str(args, "verdict")?)?;
    let batch_ref = opt_ref(args, "batch_ref")?;

    let blocking_findings: Vec<v1::FindingInput> = match args.get("blocking_findings") {
        None | Some(Value::Null) => Vec::new(),
        Some(raw) => {
            let parsed: Vec<BlockingFindingInput> =
                serde_json::from_value(raw.clone()).map_err(|err| {
                    McpError::InvalidArgument(format!("invalid blocking_findings: {err}"))
                })?;
            parsed
                .into_iter()
                .map(|item| {
                    let severity = parse_severity(&item.severity)?;
                    if item.summary.trim().is_empty() || item.affected_node_id.is_empty() {
                        return Err(McpError::InvalidArgument(
                            "blocking finding requires non-empty summary and affected_node_id"
                                .into(),
                        ));
                    }
                    Ok(v1::FindingInput {
                        severity: Some(severity as i32),
                        summary: item.summary,
                        affected_node_id: item.affected_node_id,
                        evidence_ref: item.evidence_ref.map(JsonRef::into_proto),
                        anchors: vec![],
                        code_kind: None,
                        silent_false_pass: false,
                    })
                })
                .collect::<Result<Vec<_>, McpError>>()?
        }
    };

    let follow_ups: Vec<v1::FollowUp> = match args.get("follow_ups") {
        None | Some(Value::Null) => Vec::new(),
        Some(raw) => {
            let parsed: Vec<FollowUpInput> = serde_json::from_value(raw.clone())
                .map_err(|err| McpError::InvalidArgument(format!("invalid follow_ups: {err}")))?;
            parsed
                .into_iter()
                .map(|item| {
                    let kind = parse_follow_up_kind(&item.kind)?;
                    if item.summary.trim().is_empty() || item.affected_node_id.is_empty() {
                        return Err(McpError::InvalidArgument(
                            "follow_up requires non-empty summary and affected_node_id".into(),
                        ));
                    }
                    Ok(v1::FollowUp {
                        kind: Some(kind as i32),
                        summary: item.summary,
                        affected_node_id: item.affected_node_id,
                        evidence_ref: item.evidence_ref.map(JsonRef::into_proto),
                        anchors: vec![],
                        code_kind: None,
                        silent_false_pass: false,
                    })
                })
                .collect::<Result<Vec<_>, McpError>>()?
        }
    };

    let target = default_target(daemon, actor, None, Some(node_id), None, None, None);
    let receipt = daemon
        .submit(
            actor,
            v1::ReviewSubmitRequest {
                meta: build_meta(request_id, actor, target, expected_revision),
                reviewed_sha,
                review_slot_id,
                review_generation,
                review_round,
                verdict: Some(v1::ReviewVerdict {
                    verdict: Some(verdict as i32),
                    blocking_findings,
                    follow_ups,
                    batch_ref,
                }),
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_finding_triage(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "finding_id",
            "expected_revision",
            "disposition",
            "node_id",
            "assignee",
            "reason",
            "revisit_when",
            "prerequisite",
            "client_request_id",
        ],
    )?;
    let finding_id = req_str(args, "finding_id")?;
    let expected_revision = req_u64(args, "expected_revision")?;
    let disposition = parse_triage_disposition(req_str(args, "disposition")?)?;
    let node_id = opt_str(args, "node_id")?;
    let assignee = opt_str(args, "assignee")?.map(str::to_owned);
    let reason = opt_str(args, "reason")?.map(str::to_owned);
    let revisit_when = opt_str(args, "revisit_when")?.map(str::to_owned);
    let prerequisite = opt_ref(args, "prerequisite")?;
    let target = default_target(daemon, actor, None, node_id, None, None, Some(finding_id));
    let receipt = daemon
        .submit(
            actor,
            v1::TriageFindingRequest {
                meta: build_meta(request_id, actor, target, expected_revision),
                disposition: Some(disposition as i32),
                reason,
                revisit_when,
                assignee,
                prerequisite,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_finding_update(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "finding_id",
            "expected_revision",
            "state",
            "node_id",
            "evidence_ref",
            "client_request_id",
        ],
    )?;
    let finding_id = req_str(args, "finding_id")?;
    let expected_revision = req_u64(args, "expected_revision")?;
    let state = parse_finding_state(req_str(args, "state")?)?;
    let node_id = opt_str(args, "node_id")?;
    let evidence_ref = opt_ref(args, "evidence_ref")?;
    let target = default_target(daemon, actor, None, node_id, None, None, Some(finding_id));
    let receipt = daemon
        .submit(
            actor,
            v1::UpdateFindingRequest {
                meta: build_meta(request_id, actor, target, expected_revision),
                state: Some(state as i32),
                evidence_ref,
            },
        )
        .await?;
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_lane_complete(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "node_id",
            "expected_revision",
            "head_sha",
            "attestation_ref",
            "stage_receipt",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    let node_id = opt_str(args, "node_id")?;
    let expected_revision = opt_u64(args, "expected_revision")?.unwrap_or(0);
    let target = default_target(daemon, actor, None, node_id, None, None, None);
    let meta = build_meta(request_id, actor, target, expected_revision);
    let receipt = match action {
        "mark_done" => daemon.submit(actor, v1::MarkDoneRequest { meta }).await?,
        "land_lane" => {
            let head_sha = req_str(args, "head_sha")?.to_owned();
            let attestation_ref = opt_ref(args, "attestation_ref")?;
            daemon
                .submit(
                    actor,
                    v1::LandLaneRequest {
                        meta,
                        head_sha,
                        attestation_ref,
                    },
                )
                .await?
        }
        "retry_landing" => {
            let stage_receipt = opt_ref(args, "stage_receipt")?
                .ok_or_else(|| McpError::InvalidArgument("stage_receipt is required".into()))?;
            daemon
                .submit(
                    actor,
                    v1::RetryLandingRequest {
                        meta,
                        stage_receipt: Some(stage_receipt),
                    },
                )
                .await?
        }
        other => {
            return Err(McpError::InvalidArgument(format!(
                "unknown lane_complete action {other:?}"
            )));
        }
    };
    Ok(receipt_to_json(&receipt))
}

pub(super) async fn dispatch_pr_manage(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    reject_unknown_keys(
        args,
        &[
            "action",
            "pr_id",
            "thread_id",
            "head_sha",
            "message_ref",
            "resolved",
            "client_request_id",
        ],
    )?;
    let action = req_str(args, "action")?;
    match action {
        "list_prs" => {
            let pr_id = opt_str(args, "pr_id")?.map(str::to_owned);
            let filter = pr_id.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::PullRequests { pr_id },
                    move |state, viewer| {
                        let prs: Vec<Value> = state
                            .tables
                            .prs
                            .values()
                            .filter(|pr| {
                                filter.as_deref().is_none_or(|id| ref_id(&pr.r#ref) == id)
                                    && authz::agent_can_see_pr(state, viewer, pr)
                            })
                            .map(|pr| {
                                json!({
                                    "pr_id": ref_id(&pr.r#ref),
                                    "repo_id": pr.repo_id,
                                    "number": pr.number,
                                    "lane_id": pr.lane_id,
                                    "base": pr.base,
                                    "branch": pr.branch,
                                    "head_sha": pr.head_sha,
                                    "unresolved_count": pr.unresolved_count,
                                    "queue_state": merge_queue_label(pr.queue_state),
                                    "watched": pr.watched,
                                })
                            })
                            .collect();
                        json!({ "prs": prs })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "list_checks" => {
            let pr_id = opt_str(args, "pr_id")?.map(str::to_owned);
            let filter = pr_id.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::PullRequests { pr_id },
                    move |state, viewer| {
                        let checks: Vec<Value> = state
                            .tables
                            .pr_checks
                            .values()
                            .filter(|c| {
                                filter.as_deref().is_none_or(|id| c.pr_id == id)
                                    && authz::agent_can_see_pr_id(state, viewer, &c.pr_id)
                            })
                            .map(|c| {
                                json!({
                                    "check_id": ref_id(&c.r#ref),
                                    "pr_id": c.pr_id,
                                    "name": c.name,
                                    "status": check_status_label(c.status),
                                    "head_sha": c.head_sha,
                                })
                            })
                            .collect();
                        json!({ "checks": checks })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "list_threads" => {
            let pr_id = opt_str(args, "pr_id")?.map(str::to_owned);
            let filter = pr_id.clone();
            let payload = daemon
                .read_visible(
                    actor,
                    ReadScope::PullRequests { pr_id },
                    move |state, viewer| {
                        let threads: Vec<Value> = state
                            .tables
                            .review_threads
                            .values()
                            .filter(|t| {
                                filter.as_deref().is_none_or(|id| t.pr_id == id)
                                    && authz::agent_can_see_pr_id(state, viewer, &t.pr_id)
                            })
                            .map(|t| {
                                json!({
                                    "thread_id": ref_id(&t.r#ref),
                                    "pr_id": t.pr_id,
                                    "resolved": t.resolved,
                                    "comment_count": t.comment_count,
                                })
                            })
                            .collect();
                        json!({ "threads": threads })
                    },
                )
                .await?;
            Ok((payload, false))
        }
        "reply" => {
            let thread_id = req_str(args, "thread_id")?.to_owned();
            let head_sha = req_str(args, "head_sha")?.to_owned();
            let message_ref = opt_ref(args, "message_ref")?
                .ok_or_else(|| McpError::InvalidArgument("message_ref is required".into()))?;
            let target = default_target(daemon, actor, None, None, None, None, Some(&thread_id));
            let receipt = daemon
                .submit(
                    actor,
                    v1::ReplyRequest {
                        meta: build_meta(request_id, actor, target, 0),
                        thread_id,
                        head_sha,
                        message_ref: Some(message_ref),
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        "resolve_thread" => {
            let thread_id = req_str(args, "thread_id")?.to_owned();
            let resolved = opt_bool(args, "resolved")?.unwrap_or(true);
            let target = default_target(daemon, actor, None, None, None, None, Some(&thread_id));
            let receipt = daemon
                .submit(
                    actor,
                    v1::ResolveThreadRequest {
                        meta: build_meta(request_id, actor, target, 0),
                        thread_id,
                        resolved,
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        other => Err(McpError::InvalidArgument(format!(
            "unknown pr_manage action {other:?}"
        ))),
    }
}

#[cfg(test)]
mod dispatch_tests {
    use std::sync::Arc;

    use super::*;
    use crate::clock::ManualClock;
    use crate::daemon::DaemonConfig;
    use crate::fixture::{at, ids};

    fn open_daemon(label: &str) -> (Arc<AkortDaemon>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "akort-mcp-dispatch-{label}-{}",
            uuid::Uuid::now_v7()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let daemon = AkortDaemon::open(
            DaemonConfig::new(&dir)
                .with_clock(Arc::new(ManualClock::new(at(10, 50))))
                .with_atlas_seed(),
        )
        .expect("open seeded daemon");
        (daemon, dir)
    }

    fn classify(tool: McpTool, args: Value) -> Result<ActionSpec, McpError> {
        classify_call(tool, args.as_object().expect("object"))
    }

    #[test]
    fn read_only_access_rejects_every_mutating_action() {
        for tool in McpTool::ALL {
            let Some(table) = tool_actions(tool) else {
                let spec = write_action(tool.name());
                assert!(enforce_access(tool, Access::ReadOnly, spec).is_err());
                continue;
            };
            for spec in table {
                let outcome = enforce_access(tool, Access::ReadOnly, *spec);
                let denied = spec.mutating || spec.full_only;
                assert_eq!(outcome.is_err(), denied, "{} {}", tool.name(), spec.name);
                if let Err(err) = outcome {
                    assert_eq!(err.code(), "PERMISSION_DENIED");
                }
                assert_eq!(
                    enforce_access(tool, Access::ReadOnlyGrantable, *spec).is_err(),
                    denied
                );
            }
        }
    }

    #[test]
    fn docs_list_stale_is_excluded_from_read_only_access() {
        let stale = classify(McpTool::Docs, json!({ "action": "list_stale" })).expect("stale");
        let read = classify(McpTool::Docs, json!({ "action": "search" })).expect("search");
        for access in [Access::ReadOnly, Access::ReadOnlyGrantable] {
            let denied = enforce_access(McpTool::Docs, access, stale).expect_err("stale denied");
            assert_eq!(denied.code(), "PERMISSION_DENIED");
            assert!(enforce_access(McpTool::Docs, access, read).is_ok());
        }
        assert!(enforce_access(McpTool::Docs, Access::Full, stale).is_ok());
    }

    #[test]
    fn update_only_findings_reject_triage_but_allow_update() {
        let triage =
            classify(McpTool::FindingManage, json!({ "action": "triage" })).expect("triage");
        let update =
            classify(McpTool::FindingManage, json!({ "action": "update" })).expect("update");
        let denied = enforce_access(McpTool::FindingManage, Access::UpdateOnly, triage)
            .expect_err("triage denied");
        assert_eq!(denied.code(), "PERMISSION_DENIED");
        assert!(enforce_access(McpTool::FindingManage, Access::UpdateOnly, update).is_ok());
        assert!(enforce_access(McpTool::FindingManage, Access::Full, triage).is_ok());
    }

    #[test]
    fn root_only_actions_are_denied_below_full_access() {
        for (tool, action) in [
            (McpTool::PlanManage, "review_delta"),
            (McpTool::PlanManage, "compact_plan"),
            (McpTool::AgentControl, "stop_all"),
        ] {
            let spec = classify(tool, json!({ "action": action })).expect("spec");
            assert!(enforce_access(tool, Access::Subtree, spec).is_err());
            assert!(enforce_access(tool, Access::DirectDescendants, spec).is_err());
            assert!(enforce_access(tool, Access::Full, spec).is_ok());
        }
        let edit = classify(McpTool::PlanManage, json!({ "action": "edit_node" })).expect("edit");
        assert!(enforce_access(McpTool::PlanManage, Access::Subtree, edit).is_ok());
        assert!(enforce_access(McpTool::PlanManage, Access::ReadOnly, edit).is_err());
    }

    #[test]
    fn action_enum_is_validated_with_tool_defaults() {
        assert!(matches!(
            classify(McpTool::PlanManage, json!({})),
            Err(McpError::InvalidArgument(_))
        ));
        assert!(matches!(
            classify(McpTool::PlanManage, json!({ "action": "nope" })),
            Err(McpError::InvalidArgument(_))
        ));
        assert_eq!(
            classify(McpTool::SubtreeRead, json!({}))
                .expect("default")
                .name,
            "subtree"
        );
        let verify = classify(McpTool::LaneVerify, json!({})).expect("default verify");
        assert_eq!(verify.name, "verify");
        assert!(enforce_access(McpTool::LaneVerify, Access::ReadOnly, verify).is_err());
        let attest = classify(McpTool::LaneVerify, json!({ "action": "get_attestation" }))
            .expect("attestation");
        assert!(enforce_access(McpTool::LaneVerify, Access::ReadOnly, attest).is_ok());
        assert!(
            !classify(McpTool::SubtreeRead, json!({}))
                .expect("read")
                .mutating
        );
        assert!(
            classify(McpTool::StageUpdate, json!({}))
                .expect("write")
                .mutating
        );
    }

    #[test]
    fn every_merged_tool_has_a_unique_action_table() {
        for tool in McpTool::ALL {
            if let Some(table) = tool_actions(tool) {
                let names: BTreeSet<_> = table.iter().map(|spec| spec.name).collect();
                assert_eq!(names.len(), table.len(), "{}", tool.name());
                if let Some(default) = default_action(tool) {
                    assert!(names.contains(default), "{}", tool.name());
                }
            }
        }
    }

    #[test]
    fn payload_is_error_reads_rejected_and_failed_phases() {
        assert!(payload_is_error(&json!({ "phase": "rejected" })));
        assert!(payload_is_error(&json!({ "phase": "failed" })));
        assert!(!payload_is_error(&json!({ "phase": "completed" })));
        assert!(!payload_is_error(&json!({ "nodes": [] })));
    }

    #[tokio::test]
    async fn scope_manage_and_docs_return_typed_unsupported() {
        let (daemon, dir) = open_daemon("unsupported");
        let owner = Actor::owner();
        for (tool, action) in [
            (McpTool::ScopeManage, "get"),
            (McpTool::Docs, "search"),
            (McpTool::Docs, "index"),
        ] {
            let err = dispatch_mcp_tool(
                &daemon,
                &owner,
                tool,
                Access::Full,
                &json!({ "action": action }),
            )
            .await
            .expect_err("unsupported");
            assert_eq!(err.code(), "UNSUPPORTED", "{}", tool.name());
            assert!(err.to_string().contains("Wave 3C (migration 0008)"));
        }
        let denied = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::Docs,
            Access::ReadOnlyGrantable,
            &json!({ "action": "upsert" }),
        )
        .await
        .expect_err("writes denied before the stub");
        assert_eq!(denied.code(), "PERMISSION_DENIED");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn not_served_backends_return_unsupported_after_validation_and_before_the_service() {
        let (daemon, dir) = open_daemon("wave3c");
        let owner = Actor::owner();
        let cases = [
            (
                McpTool::StageUpdate,
                json!({ "check_id": "c" }),
                "akort.stage_update",
            ),
            (McpTool::AskParent, json!({}), "akort.ask_parent"),
            (
                McpTool::Escalate,
                json!({ "request_id": "r" }),
                "akort.escalate",
            ),
            (
                McpTool::PlanManage,
                json!({
                    "action": "review_delta",
                    "structural_revision": 1,
                    "review_generation": 1,
                    "decision": "approve"
                }),
                "akort.plan_manage/review_delta",
            ),
            (
                McpTool::ContractManage,
                json!({
                    "action": "publish",
                    "node_id": ids::NODE_MAP_VIEW,
                    "name": "c",
                    "expected_version": 1,
                    "signature_ref": { "kind": "stages", "id": "s" }
                }),
                "akort.contract_manage/publish",
            ),
            (
                McpTool::WaveManage,
                json!({
                    "action": "open",
                    "parent_id": ids::AGENT_COORDINATOR,
                    "rule": "quorum",
                    "expected_count": 2,
                    "failure_policy": "fail_fast"
                }),
                "akort.wave_manage/open",
            ),
            (
                McpTool::WaveManage,
                json!({ "action": "seal", "wave_id": "w", "expected_generation": 1 }),
                "akort.wave_manage/seal",
            ),
            (
                McpTool::WatcherNotify,
                json!({
                    "watcher_id": "w",
                    "watcher_generation": 1,
                    "trigger_key": "k",
                    "result_ref": { "kind": "artifacts", "id": "a" }
                }),
                "akort.watcher_notify",
            ),
        ];
        for (tool, args, label) in &cases {
            let err = dispatch_mcp_tool(&daemon, &owner, *tool, Access::Full, args)
                .await
                .expect_err("not served");
            assert_eq!(err.code(), "UNSUPPORTED", "{label}");
            assert!(
                err.to_string()
                    .contains(&format!("{label} is not available until Wave 3C")),
                "{err}"
            );
            let action = args.get("action").and_then(Value::as_str).unwrap_or("");
            assert!(is_wave3c_gated(*tool, action), "{label}");
            let invalid = match args.get("action") {
                Some(action) => json!({ "action": action }),
                None => json!({ "unexpected_key": true }),
            };
            let err = dispatch_mcp_tool(&daemon, &owner, *tool, Access::Full, &invalid)
                .await
                .expect_err("invalid arguments");
            assert_eq!(err.code(), "INVALID_ARGUMENT", "{label} validates first");
        }
        let open = |extra: Value| {
            let mut args = json!({ "action": "open", "parent_id": ids::AGENT_COORDINATOR });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            args
        };
        let notify = |result_ref: Value| {
            json!({
                "watcher_id": "w",
                "watcher_generation": 1,
                "trigger_key": "k",
                "result_ref": result_ref
            })
        };
        let malformed = [
            (McpTool::WaveManage, open(json!({ "rule": "most" }))),
            (McpTool::WaveManage, open(json!({ "expected_count": -1 }))),
            (
                McpTool::WaveManage,
                open(json!({ "failure_policy": "retry" })),
            ),
            (
                McpTool::WaveManage,
                json!({ "action": "seal", "wave_id": "w", "expected_generation": "one" }),
            ),
            (
                McpTool::WatcherNotify,
                notify(json!({ "kind": "artifacts" })),
            ),
            (McpTool::WatcherNotify, notify(json!("not-a-ref"))),
        ];
        for (tool, args) in &malformed {
            let err = dispatch_mcp_tool(&daemon, &owner, *tool, Access::Full, args)
                .await
                .expect_err("malformed");
            assert_eq!(err.code(), "INVALID_ARGUMENT", "{} {args}", tool.name());
        }
        for (tool, action) in [
            (McpTool::PlanManage, "list_nodes"),
            (McpTool::ContractManage, "list"),
            (McpTool::WaveManage, "list"),
        ] {
            let outcome = dispatch_mcp_tool(
                &daemon,
                &owner,
                tool,
                Access::ReadOnly,
                &json!({ "action": action }),
            )
            .await;
            assert!(
                !matches!(&outcome, Err(McpError::Unsupported(_))),
                "{} {action} stays served: {outcome:?}",
                tool.name()
            );
        }
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wave_members_list_for_a_lead_narrowed_to_wave_manage_on_both_transports() {
        use crate::mcp::auth::{McpTokenAuthority, MintTokenSpec};
        use akort_proto::v1::tree_service_server::TreeService;
        let (daemon, dir) = open_daemon("wave-members");
        let authority = McpTokenAuthority::new().expect("authority");
        let mut bearers = Vec::new();
        daemon
            .host(|tx| {
                let r#ref = Some(tx.make_ref("waves", "wave-lead", 1));
                tx.put(v1::Wave {
                    r#ref,
                    parent_id: ids::AGENT_LOCATION_STREAM.into(),
                    ..Default::default()
                });
                let mut member = tx
                    .get::<v1::Agent>(ids::AGENT_EVENTS)
                    .cloned()
                    .expect("seeded member");
                member.wave_id = Some("wave-lead".into());
                tx.put(member);
                Ok(())
            })
            .await
            .expect("host")
            .expect("put wave");
        for agent_id in [ids::AGENT_LOCATION_STREAM, ids::AGENT_CLIENT] {
            crate::mcp::tools::tests::install_live_pin(&daemon, agent_id).await;
            let minted = authority
                .mint_agent_token(
                    &daemon,
                    MintTokenSpec {
                        agent_id: agent_id.into(),
                        role_key: "lead".into(),
                        mission_id: ids::MISSION_LIVE.into(),
                        owner_epoch: 1,
                        pin_generation: daemon.read(move |state| {
                            state
                                .get::<v1::Pin>(agent_id)
                                .map_or(0, |pin| pin.generation)
                        }),
                    },
                )
                .await
                .expect("mint lead");
            bearers.push(minted.bearer().to_owned());
        }
        let narrowed = json!({ "allowed_builtin_tools": ["wave_manage"] }).to_string();
        daemon
            .host(move |tx| {
                crate::storage::set_meta(
                    tx.sql,
                    &format!("{}lead", crate::harness::ROLE_CONFIG_META_PREFIX),
                    &narrowed,
                )
                .map_err(|_| crate::error::issue(v1::IssueCode::Unsupported))?;
                Ok(())
            })
            .await
            .expect("host")
            .expect("narrow lead");
        let owner_members = 1;
        let args = json!({ "action": "list_members", "wave_id": "wave-lead" });
        let service = crate::server::AkortService::new(daemon.clone());
        let grpc = |bearer: &str| {
            let mut request = tonic::Request::new(v1::ListWaveMembersRequest {
                wave_id: "wave-lead".into(),
                ..Default::default()
            });
            request.metadata_mut().insert(
                crate::server::CREDENTIAL_HEADER,
                tonic::metadata::MetadataValue::try_from(bearer).expect("metadata"),
            );
            request
        };

        let own = authority
            .verify_agent_token(&daemon, &bearers[0])
            .await
            .expect("verify own-wave lead");
        let listed = dispatch_mcp_tool(&daemon, &own, McpTool::WaveManage, Access::Full, &args)
            .await
            .expect("lead lists its own wave");
        let members = listed["members"]
            .as_array()
            .or_else(|| listed["result"]["members"].as_array())
            .expect("members array");
        assert_eq!(members.len(), owner_members);
        let rows = service
            .list_wave_members(grpc(&bearers[0]))
            .await
            .expect("grpc lead lists its own wave")
            .into_inner()
            .rows;
        assert_eq!(rows.len(), owner_members);

        let foreign = authority
            .verify_agent_token(&daemon, &bearers[1])
            .await
            .expect("verify sibling lead");
        dispatch_mcp_tool(&daemon, &foreign, McpTool::WaveManage, Access::Full, &args)
            .await
            .expect_err("a lead cannot list a sibling's wave");
        assert_eq!(
            service
                .list_wave_members(grpc(&bearers[1]))
                .await
                .expect_err("grpc denies a sibling's wave")
                .code(),
            tonic::Code::PermissionDenied
        );
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn footnote2_ancestors_omit_agents_above_the_caller() {
        use crate::mcp::auth::{McpTokenAuthority, MintTokenSpec};
        let (daemon, dir) = open_daemon("ancestors");
        crate::mcp::tools::tests::install_live_pin(&daemon, ids::AGENT_EVENTS).await;
        let authority = McpTokenAuthority::new().expect("authority");
        let minted = authority
            .mint_agent_token(
                &daemon,
                MintTokenSpec {
                    agent_id: ids::AGENT_EVENTS.into(),
                    role_key: "lead".into(),
                    mission_id: ids::MISSION_LIVE.into(),
                    owner_epoch: 1,
                    pin_generation: daemon.read(|state| {
                        state
                            .get::<v1::Pin>(ids::AGENT_EVENTS)
                            .map_or(0, |pin| pin.generation)
                    }),
                },
            )
            .await
            .expect("mint lead");
        let lead = authority
            .verify_agent_token(&daemon, minted.bearer())
            .await
            .expect("verify lead");
        let args = json!({ "action": "ancestors", "agent_id": ids::AGENT_REPLAY_TESTS });
        let ids_of = |payload: &Value| -> Vec<String> {
            payload["result"]["ancestors"]
                .as_array()
                .or_else(|| payload["ancestors"].as_array())
                .expect("ancestors array")
                .iter()
                .map(|a| a["agent_id"].as_str().expect("agent id").to_owned())
                .collect()
        };
        let owner_view = dispatch_mcp_tool(
            &daemon,
            &Actor::owner(),
            McpTool::SubtreeRead,
            Access::Full,
            &args,
        )
        .await
        .expect("owner ancestors");
        assert_eq!(
            ids_of(&owner_view),
            [
                ids::AGENT_EVENTS,
                ids::AGENT_LOCATION_STREAM,
                ids::AGENT_COORDINATOR
            ]
        );
        let lead_view =
            dispatch_mcp_tool(&daemon, &lead, McpTool::SubtreeRead, Access::Full, &args)
                .await
                .expect("lead ancestors of its direct child");
        assert_eq!(ids_of(&lead_view), [ids::AGENT_EVENTS]);
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn dispatch_enforces_access_before_touching_the_daemon() {
        let (daemon, dir) = open_daemon("access");
        let owner = Actor::owner();
        let denied = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::PlanManage,
            Access::ReadOnly,
            &json!({ "action": "edit_node", "node_id": ids::NODE_MAP_VIEW }),
        )
        .await
        .expect_err("read-only cannot edit");
        assert_eq!(denied.code(), "PERMISSION_DENIED");
        let denied = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::FindingManage,
            Access::UpdateOnly,
            &json!({ "action": "triage", "finding_id": "f", "expected_revision": 1, "disposition": "fix_now" }),
        )
        .await
        .expect_err("update-only cannot triage");
        assert_eq!(denied.code(), "PERMISSION_DENIED");
        let invalid = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::PlanManage,
            Access::Full,
            &json!({ "action": "explode" }),
        )
        .await
        .expect_err("unknown action");
        assert_eq!(invalid.code(), "INVALID_ARGUMENT");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plan_manage_dispatches_reads_and_lane_inspect() {
        let (daemon, dir) = open_daemon("plan");
        let owner = Actor::owner();
        let nodes = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::PlanManage,
            Access::Full,
            &json!({ "action": "list_nodes", "mission_id": ids::MISSION_LIVE, "client_request_id": akort_proto::new_request_id() }),
        )
        .await
        .expect("list_nodes");
        assert_eq!(nodes["view"], "nodes");
        assert!(!nodes["nodes"].as_array().expect("nodes").is_empty());

        let gate = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::PlanManage,
            Access::ReadOnly,
            &json!({ "action": "get_lane_gate", "node_id": ids::NODE_MAP_VIEW }),
        )
        .await
        .expect("get_lane_gate");
        assert_eq!(gate["view"], "lane_gate");

        let inspect = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::PlanManage,
            Access::ReadOnly,
            &json!({ "action": "lane_inspect", "node_id": ids::NODE_MAP_VIEW }),
        )
        .await
        .expect("lane_inspect");
        assert_eq!(inspect["node_id"], ids::NODE_MAP_VIEW);
        assert!(inspect["diffstat"].is_null());
        for key in ["verification", "review", "gate", "findings", "pr"] {
            assert!(inspect.get(key).is_some(), "missing {key}");
        }
        assert!(
            serde_json::to_string(&inspect).expect("json").len() < 1_200,
            "lane_inspect stays compact"
        );

        let missing = dispatch_mcp_tool(
            &daemon,
            &owner,
            McpTool::PlanManage,
            Access::Full,
            &json!({ "action": "lane_inspect", "node_id": "no-such-lane" }),
        )
        .await
        .expect_err("missing lane");
        assert_eq!(missing.code(), "NOT_FOUND");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn every_spawn_tool_carries_its_task_text_inline() {
        use super::super::actions::{Prepared, SpawnKind, prepare_spawn};
        let (daemon, dir) = open_daemon("task-ref");
        let owner = Actor::owner();
        let cases = [
            (
                McpTool::SpawnCoordinator,
                json!({ "task": "epic", "systems": ["a", "b", "c"] }),
            ),
            (McpTool::SpawnLead, json!({ "task": "feature" })),
            (
                McpTool::Implement,
                json!({ "owned_files": ["a.rs"], "task": "fix" }),
            ),
            (
                McpTool::Fanout,
                json!({ "recipe": "r", "instances": [{ "file": "a.rs" }] }),
            ),
            (McpTool::Research, json!({ "question": "why" })),
            (McpTool::Spec, json!({ "goal": "design" })),
            (McpTool::RequestSpecReview, json!({ "plan_id": "plan-1" })),
            (
                McpTool::RequestReview,
                json!({ "lane_id": ids::NODE_MAP_VIEW, "head_sha": ids::HEAD_248 }),
            ),
            (McpTool::RunTests, json!({ "commands": ["cargo test"] })),
        ];
        let mut kinds: Vec<_> = cases
            .into_iter()
            .map(|(tool, args)| (SpawnKind::Tool(tool), args))
            .collect();
        kinds.push((
            SpawnKind::Custom,
            json!({ "role_key": "auditor", "task": "audit", "owned_files": ["a.rs"] }),
        ));
        for (kind, mut args) in kinds {
            let map = args.as_object_mut().expect("object");
            map.insert("parent_id".into(), json!(ids::AGENT_COORDINATOR));
            map.insert("mission_id".into(), json!(ids::MISSION_LIVE));
            let Prepared::Ready(request) =
                prepare_spawn(&daemon, &owner, kind, map, &akort_proto::new_request_id())
                    .await
                    .unwrap_or_else(|err| panic!("{kind:?}: {err}"))
            else {
                panic!("{kind:?} was rejected");
            };
            assert!(request.task_ref.is_none(), "{kind:?}");
            assert!(
                request
                    .task_text
                    .as_deref()
                    .is_some_and(|text| !text.is_empty()),
                "{kind:?}"
            );
            let expected = match kind {
                SpawnKind::Tool(tool) => tool.spawn_action(),
                SpawnKind::Custom => Some(v1::SpawnAction::DelegateCustom),
            };
            assert_eq!(request.action, expected.map(|a| a as i32), "{kind:?}");
        }
        for tool in [McpTool::SpawnLead, McpTool::Research, McpTool::Spec] {
            let args = json!({ "parent_id": ids::AGENT_COORDINATOR });
            let err = dispatch_mcp_tool(&daemon, &owner, tool, Access::Full, &args)
                .await
                .expect_err("missing task");
            assert_eq!(err.code(), "INVALID_ARGUMENT", "{}", tool.name());
        }
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delegate_custom_routes_through_the_spawn_path_when_mounted() {
        use crate::mcp::auth::{McpTokenAuthority, MintTokenSpec};
        let (daemon, dir) = open_daemon("custom");
        let surface = RoleSurface {
            allowed_builtin_tools: None,
            custom_roles: vec!["auditor".into()],
        };
        let authority = McpTokenAuthority::new().expect("authority");
        let mut actors = Vec::new();
        for (agent, role) in [
            (ids::AGENT_LOCATION_STREAM, "lead"),
            (ids::AGENT_OFFLINE_SUITE, "worker"),
        ] {
            let minted = authority
                .mint_agent_token(
                    &daemon,
                    MintTokenSpec {
                        agent_id: agent.into(),
                        role_key: role.into(),
                        mission_id: ids::MISSION_LIVE.into(),
                        owner_epoch: 1,
                        pin_generation: daemon.read(|state| {
                            state.get::<v1::Pin>(agent).map_or(0, |pin| pin.generation)
                        }),
                    },
                )
                .await
                .expect("mint");
            actors.push(
                authority
                    .verify_agent_token(&daemon, minted.bearer())
                    .await
                    .expect("verify"),
            );
        }
        async fn call(
            daemon: &AkortDaemon,
            actor: &Actor,
            surface: Option<&RoleSurface>,
            args: Value,
        ) -> Result<ToolCallResult, McpError> {
            let args = args.as_object().expect("object").clone();
            let ActorKind::Agent { role_key, .. } = &actor.kind else {
                unreachable!("agent actors only");
            };
            let role = CanonicalRole::parse(role_key).expect("canonical test actor");
            let agent = surface.map(|surface| (role, surface));
            super::super::dispatch_delegate_custom_call(daemon, actor, agent, args).await
        }
        let valid = json!({ "role_key": "auditor", "task": "audit the lane" });

        let hidden = call(&daemon, &actors[1], Some(&surface), valid.clone())
            .await
            .expect_err("role lacks it");
        assert_eq!(hidden.code(), "NOT_FOUND");
        let unconfigured = call(
            &daemon,
            &actors[0],
            Some(&RoleSurface::default()),
            valid.clone(),
        )
        .await
        .expect_err("no custom roles");
        assert_eq!(unconfigured.code(), "NOT_FOUND");
        let ghost = call(
            &daemon,
            &actors[0],
            Some(&surface),
            json!({ "role_key": "ghost", "task": "t" }),
        )
        .await
        .expect_err("unconfigured role key");
        assert_eq!(ghost.code(), "INVALID_ARGUMENT");
        let no_task = call(
            &daemon,
            &actors[0],
            Some(&surface),
            json!({ "role_key": "auditor" }),
        )
        .await
        .expect_err("task required");
        assert_eq!(no_task.code(), "INVALID_ARGUMENT");

        let owner = Actor::owner();
        let owner_meta = || {
            Some(v1::CommandMeta {
                client_request_id: akort_proto::new_request_id(),
                device_id: owner.device.clone(),
                target: Some(v1::Target {
                    environment_id: daemon.environment_id().to_owned(),
                    entity_id: Some("auditor".into()),
                    ..Default::default()
                }),
                expected_revision: 0,
            })
        };
        let body = br#"{"label":"Auditor"}"#;
        let staged = daemon
            .submit(
                &owner,
                v1::StageBatchRequest {
                    meta: owner_meta(),
                    batch_id: "custom-auditor".into(),
                    purpose: Some(v1::StagePurpose::Config as i32),
                    ordinal: 0,
                    chunk: body.to_vec(),
                    final_chunk: true,
                    digest: crate::staging::digest(body),
                },
            )
            .await
            .expect("stage role config");
        let created = daemon
            .submit(
                &owner,
                v1::UpdateRoleRequest {
                    meta: owner_meta(),
                    config_ref: staged.result,
                },
            )
            .await
            .expect("owner UpdateRole");
        assert_eq!(
            created.phase,
            Some(v1::ReceiptPhase::Completed as i32),
            "{created:?}"
        );

        let spawned = call(&daemon, &actors[0], Some(&surface), valid)
            .await
            .expect("mounted call reaches the service layer");
        assert!(!spawned.is_error, "{:?}", spawned.payload);
        assert_eq!(
            spawned.payload["phase"], "accepted",
            "{:?}",
            spawned.payload
        );
        assert_eq!(spawned.payload["result"]["kind"], "agents");
        let child_id = spawned.payload["result"]["id"]
            .as_str()
            .expect("child agent ref id")
            .to_owned();
        let child_role = daemon.read(|state| {
            state
                .get::<v1::Agent>(&child_id)
                .map(|agent| agent.role_key.clone())
        });
        assert_eq!(child_role.as_deref(), Some("auditor"));

        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn custom_role_child_can_hold_a_verified_mcp_token() {
        use crate::mcp::auth::{McpTokenAuthority, MintTokenSpec};
        let (daemon, dir) = open_daemon("custom-token");
        daemon
            .host(|tx| {
                crate::storage::set_meta(
                    tx.sql,
                    &format!("{}auditor", crate::harness::ROLE_CONFIG_META_PREFIX),
                    "{}",
                )
                .map_err(|_| crate::error::issue(v1::IssueCode::Unsupported))?;
                Ok(())
            })
            .await
            .expect("host")
            .expect("configure custom role");
        let authority = McpTokenAuthority::new().expect("authority");
        let mint = |agent_id: String, role_key: &'static str| {
            let daemon = daemon.clone();
            let authority = &authority;
            async move {
                let pin_generation = daemon.read(|state| {
                    state
                        .get::<v1::Pin>(&agent_id)
                        .map_or(0, |pin| pin.generation)
                });
                let minted = authority
                    .mint_agent_token(
                        &daemon,
                        MintTokenSpec {
                            agent_id,
                            role_key: role_key.into(),
                            mission_id: ids::MISSION_LIVE.into(),
                            owner_epoch: 1,
                            pin_generation,
                        },
                    )
                    .await?;
                authority.verify_agent_token(&daemon, minted.bearer()).await
            }
        };
        let lead = mint(ids::AGENT_LOCATION_STREAM.into(), "lead")
            .await
            .expect("lead token");
        let surface = RoleSurface {
            allowed_builtin_tools: None,
            custom_roles: vec!["auditor".into()],
        };
        let spawned = super::super::dispatch_delegate_custom_call(
            &daemon,
            &lead,
            Some((CanonicalRole::Lead, &surface)),
            json!({ "role_key": "auditor", "task": "audit the lane" })
                .as_object()
                .expect("object")
                .clone(),
        )
        .await
        .expect("custom spawn");
        let child_id = spawned.payload["result"]["id"]
            .as_str()
            .expect("child agent ref id")
            .to_owned();
        crate::mcp::tools::tests::install_live_pin(&daemon, &child_id).await;
        let child = mint(child_id.clone(), "auditor")
            .await
            .expect("custom child mints and verifies a token");
        assert!(matches!(
            &child.kind,
            ActorKind::Agent { agent_id, role_key, .. }
                if agent_id == &child_id && role_key == "auditor"
        ));
        let listed = super::super::list_configured_tools_for_actor(&daemon, &child)
            .await
            .expect("custom child lists tools");
        assert_eq!(listed, list_tools_for_role(CanonicalRole::Researcher));
        let implement = super::super::dispatch_builtin_tool(
            &daemon,
            &child,
            "akort.implement",
            json!({ "parent_id": child_id, "owned_files": ["src/a.rs"] }),
        )
        .await
        .expect_err("implement is outside the researcher class");
        assert_eq!(implement.code(), "PERMISSION_DENIED");

        let narrowed = serde_json::json!({ "allowed_builtin_tools": ["plan_read"] }).to_string();
        daemon
            .host(move |tx| {
                crate::storage::set_meta(
                    tx.sql,
                    &format!("{}auditor", crate::harness::ROLE_CONFIG_META_PREFIX),
                    &narrowed,
                )
                .map_err(|_| crate::error::issue(v1::IssueCode::Unsupported))?;
                Ok(())
            })
            .await
            .expect("host")
            .expect("narrow custom role");
        let allow = vec!["plan_read".to_owned()];
        let expected = super::super::project_tools_for_role(
            CanonicalRole::Researcher,
            &RoleSurface {
                allowed_builtin_tools: Some(allow),
                custom_roles: vec!["auditor".into()],
            },
        );
        let narrowed_list = super::super::list_configured_tools_for_actor(&daemon, &child)
            .await
            .expect("narrowed list");
        assert_eq!(narrowed_list, expected);
        assert!(
            narrowed_list.len() < listed.len(),
            "the allowlist only narrows"
        );

        let ghost = mint(ids::AGENT_OFFLINE_SUITE.into(), "ghost")
            .await
            .expect_err("unconfigured custom key cannot mint");
        assert_eq!(ghost.code(), "INVALID_ARGUMENT");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn staged_task_is_accepted_by_the_scheduler_for_a_real_spawn() {
        use crate::mcp::auth::{McpTokenAuthority, MintTokenSpec};
        let (daemon, dir) = open_daemon("real-spawn");
        let authority = McpTokenAuthority::new().expect("authority");
        crate::mcp::tools::tests::install_live_pin(&daemon, ids::AGENT_CLIENT).await;
        let minted = authority
            .mint_agent_token(
                &daemon,
                MintTokenSpec {
                    agent_id: ids::AGENT_CLIENT.into(),
                    role_key: "lead".into(),
                    mission_id: ids::MISSION_LIVE.into(),
                    owner_epoch: 1,
                    pin_generation: daemon.read(|state| {
                        state
                            .get::<v1::Pin>(ids::AGENT_CLIENT)
                            .map_or(0, |pin| pin.generation)
                    }),
                },
            )
            .await
            .expect("mint");
        let lead = authority
            .verify_agent_token(&daemon, minted.bearer())
            .await
            .expect("verify");
        let payload = dispatch_mcp_tool(
            &daemon,
            &lead,
            McpTool::Research,
            Access::Full,
            &json!({
                "question": "what changed in the router?",
                "route_ref": { "kind": "pool", "id": ids::POOL_CLAUDE },
            }),
        )
        .await
        .expect("research spawn");
        assert_eq!(payload["phase"], "accepted", "{payload}");
        assert_eq!(payload["result"]["kind"], "agents", "{payload}");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn retried_spawn_with_one_client_request_id_replays_one_child_and_one_queue_item() {
        use crate::mcp::auth::{McpTokenAuthority, MintTokenSpec};
        let (daemon, dir) = open_daemon("retry");
        let authority = McpTokenAuthority::new().expect("authority");
        crate::mcp::tools::tests::install_live_pin(&daemon, ids::AGENT_CLIENT).await;
        let minted = authority
            .mint_agent_token(
                &daemon,
                MintTokenSpec {
                    agent_id: ids::AGENT_CLIENT.into(),
                    role_key: "lead".into(),
                    mission_id: ids::MISSION_LIVE.into(),
                    owner_epoch: 1,
                    pin_generation: daemon.read(|state| {
                        state
                            .get::<v1::Pin>(ids::AGENT_CLIENT)
                            .map_or(0, |pin| pin.generation)
                    }),
                },
            )
            .await
            .expect("mint");
        let lead = authority
            .verify_agent_token(&daemon, minted.bearer())
            .await
            .expect("verify");
        let counts =
            || daemon.read(|state| (state.tables.agents.len(), state.tables.queue_items.len()));
        let before = counts();
        let args = json!({
            "question": "what changed in the router?",
            "route_ref": { "kind": "pool", "id": ids::POOL_CLAUDE },
            "client_request_id": akort_proto::new_request_id(),
        });
        let first = dispatch_mcp_tool(&daemon, &lead, McpTool::Research, Access::Full, &args)
            .await
            .expect("first call");
        let after_first = counts();
        let second = dispatch_mcp_tool(&daemon, &lead, McpTool::Research, Access::Full, &args)
            .await
            .expect("retry");
        assert_eq!(first["phase"], "accepted", "{first}");
        assert_eq!(first, second, "a retry returns the same receipt");
        assert_eq!(after_first.0, before.0 + 1, "one child");
        assert_eq!(after_first.1, before.1 + 1, "one queue item");
        assert_eq!(counts(), after_first, "the retry creates nothing");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn implement_precheck_rejects_oversized_slices_before_the_service() {
        let (daemon, dir) = open_daemon("slice");
        let lead = Actor::agent(
            "tok-lead",
            ids::AGENT_COORDINATOR,
            "lead",
            ids::MISSION_LIVE,
            1,
            0,
        );
        let call = |n: usize| {
            let paths: Vec<String> = (0..n).map(|i| format!("src/f{i}.rs")).collect();
            json!({ "parent_id": ids::AGENT_COORDINATOR, "owned_files": paths })
        };
        let zero = dispatch_mcp_tool(&daemon, &lead, McpTool::Implement, Access::Full, &call(0))
            .await
            .expect_err("zero files");
        assert_eq!(zero.code(), "INVALID_ARGUMENT");
        let rejected =
            dispatch_mcp_tool(&daemon, &lead, McpTool::Implement, Access::Full, &call(5))
                .await
                .expect("typed rejection is a payload");
        assert!(payload_is_error(&rejected));
        assert_eq!(rejected["issue"]["code"], "ISSUE_CODE_SLICE_TOO_LARGE");
        assert_eq!(rejected["next_call"], "akort.implement");
        assert_eq!(
            rejected["args"]["owned_files"]
                .as_array()
                .expect("files")
                .len(),
            4
        );
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
