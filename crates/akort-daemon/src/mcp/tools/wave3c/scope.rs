//! Wave 3C lead scope tools: lane inspection.

use super::super::*;

/// Compact lane state for leads: gate, review, verification and finding counts. There is no diffstat source in daemon state yet, so `diffstat` is always null.
pub(in crate::mcp::tools) async fn plan_lane_inspect(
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
    let state_lock = daemon.store.state.clone();
    let gated = daemon
        .query_ledger(move |sql| {
            let state = &*state_lock.read();
            let Some(gate) = plan_engine::lane_gate(state, sql, &env_id, &target)? else {
                return Ok(None);
            };
            let blockers = match gate.blockers_ref.as_ref() {
                Some(bref) => plan_engine::blockers_for(state, sql, &env_id, bref)?,
                None => Vec::new(),
            };
            Ok(Some((gate, blockers)))
        })
        .await?;
    let payload = daemon
        .read_visible(actor, scope, move |state, viewer| {
            let node = state
                .get::<v1::PlanNode>(&node_id)
                .filter(|_| authz::agent_can_see_node(state, viewer, &node_id))?;
            let (gate, blockers) = gated?;
            let meta = state.internal.nodes.get(&node_id);
            let mut reasons: Vec<String> = blockers.into_iter().map(|b| b.reason_code).collect();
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

#[cfg(test)]
mod tests {
    use super::super::super::handlers::dispatch_tests::open_daemon;
    use super::super::super::*;
    use crate::mcp::catalog::{Access, McpTool};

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
}
