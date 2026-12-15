//! Wave 3C wave tools: wave management, watcher notifications and subtree reads.

use super::super::*;
use crate::mcp::catalog::McpTool;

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

pub(in crate::mcp::tools) async fn dispatch_wave_manage(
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

pub(in crate::mcp::tools) async fn dispatch_subtree_read(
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
        "list_waves" => Err(McpError::Unsupported(
            "subtree_read/list_waves is not available until Wave 3C".into(),
        )),
        other => Err(McpError::InvalidArgument(format!(
            "unknown subtree_read action {other:?}"
        ))),
    }
}

pub(in crate::mcp::tools) async fn dispatch_watcher_notify(
    _daemon: &AkortDaemon,
    _actor: &Actor,
    args: &Map<String, Value>,
    _request_id: &str,
) -> Result<(Value, bool), McpError> {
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
