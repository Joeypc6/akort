//! Wave 3C mission-control tools: stage updates, parent questions and escalations.

use super::super::*;
use crate::mcp::catalog::McpTool;

pub(in crate::mcp::tools) async fn dispatch_stage_update(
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

pub(in crate::mcp::tools) async fn dispatch_ask_parent(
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

pub(in crate::mcp::tools) async fn dispatch_escalate(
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

#[cfg(test)]
mod tests {
    use super::super::super::handlers::dispatch_tests::open_daemon;
    use super::super::super::*;
    use crate::fixture::ids;
    use crate::mcp::catalog::{Access, McpTool};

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
}
