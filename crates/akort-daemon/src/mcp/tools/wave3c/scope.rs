//! Wave 3C lead scope tools: the scope ledger and lane inspection.

use super::super::*;

const SCOPE_UPDATE_KEYS: &[&str] = &[
    "objective",
    "in_scope",
    "non_goals",
    "locked_decisions",
    "invariants",
    "wave_entry",
    "acceptance_criteria",
];

fn opt_strings(args: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, McpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|_| McpError::InvalidArgument(format!("{key} must be an array of strings"))),
    }
}

fn parse_criterion_state(raw: &str) -> Result<v1::ScopeCriterionState, McpError> {
    match raw {
        "open" => Ok(v1::ScopeCriterionState::Open),
        "verified" => Ok(v1::ScopeCriterionState::Verified),
        "waived" => Ok(v1::ScopeCriterionState::Waived),
        other => Err(McpError::InvalidArgument(format!(
            "unknown criterion status {other:?}"
        ))),
    }
}

fn criterion_state_label(criterion: &v1::ScopeCriterion) -> &'static str {
    match criterion.state() {
        v1::ScopeCriterionState::Open => "open",
        v1::ScopeCriterionState::Verified => "verified",
        v1::ScopeCriterionState::Waived => "waived",
    }
}

fn parse_criteria(
    args: &Map<String, Value>,
    actor: &Actor,
) -> Result<Vec<v1::ScopeCriterion>, McpError> {
    let Some(raw) = args.get("acceptance_criteria").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .ok_or_else(|| McpError::InvalidArgument("acceptance_criteria must be an array".into()))?;
    items
        .iter()
        .map(|item| {
            let item = item.as_object().ok_or_else(|| {
                McpError::InvalidArgument("acceptance_criteria items must be objects".into())
            })?;
            reject_unknown_keys(item, &["id", "description", "status", "evidence_ref"])?;
            let state = opt_str(item, "status")?
                .map(parse_criterion_state)
                .transpose()?
                .unwrap_or(v1::ScopeCriterionState::Open);
            Ok(v1::ScopeCriterion {
                id: req_str(item, "id")?.to_owned(),
                description: opt_str(item, "description")?.unwrap_or_default().to_owned(),
                state: Some(state as i32),
                evidence_ref: opt_ref(item, "evidence_ref")?,
                waived_by: (state == v1::ScopeCriterionState::Waived)
                    .then(|| actor.principal.clone()),
                reason: None,
            })
        })
        .collect()
}

fn scope_patch(args: &Map<String, Value>, actor: &Actor) -> Result<v1::LeadScopePatch, McpError> {
    let list = |key| {
        Ok::<_, McpError>(opt_strings(args, key)?.map(|values| v1::ScopeStringList { values }))
    };
    Ok(v1::LeadScopePatch {
        objective: opt_str(args, "objective")?.map(str::to_owned),
        in_scope: list("in_scope")?,
        non_goals: list("non_goals")?,
        locked_decisions: opt_strings(args, "locked_decisions")?.map(|values| {
            v1::LockedDecisionList {
                values: values
                    .into_iter()
                    .map(|text| v1::LockedDecision {
                        text,
                        adr_ref: None,
                    })
                    .collect(),
            }
        }),
        invariants: list("invariants")?,
        criteria: parse_criteria(args, actor)?,
        wave_journal: opt_str(args, "wave_entry")?
            .map(|summary| v1::WaveJournalEntry {
                wave_id: String::new(),
                summary: summary.to_owned(),
            })
            .into_iter()
            .collect(),
        ..Default::default()
    })
}

fn criterion_json(criterion: &v1::ScopeCriterion) -> Value {
    json!({
        "id": criterion.id,
        "description": criterion.description,
        "status": criterion_state_label(criterion),
        "evidence_ref": criterion.evidence_ref.as_ref().map(JsonRef::from),
        "waived_by": criterion.waived_by,
        "reason": criterion.reason,
    })
}

fn scope_json(scope: &v1::LeadScope) -> Value {
    json!({
        "mission_id": scope.mission_id,
        "agent_id": scope.agent_id,
        "revision": scope.r#ref.as_ref().map_or(0, |r| r.revision),
        "plan_node_id": scope.plan_node_id,
        "objective": scope.objective,
        "in_scope": scope.in_scope,
        "non_goals": scope.non_goals,
        "locked_decisions": scope.locked_decisions.iter().map(|d| &d.text).collect::<Vec<_>>(),
        "invariants": scope.invariants,
        "acceptance_criteria": scope.criteria.iter().map(criterion_json).collect::<Vec<_>>(),
        "wave_journal": scope.wave_journal.iter().map(|e| json!({ "wave_id": e.wave_id, "summary": e.summary })).collect::<Vec<_>>(),
    })
}

/// `akort.scope_manage`: the caller's own ledger in its mission (or `mission_id`).
pub(in crate::mcp::tools) async fn dispatch_scope_manage(
    daemon: &AkortDaemon,
    actor: &Actor,
    action: &str,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    let mut allowed = vec!["action", "mission_id", "client_request_id"];
    if action == "update" {
        allowed.push("expected_revision");
        allowed.extend_from_slice(SCOPE_UPDATE_KEYS);
    }
    reject_unknown_keys(args, &allowed)?;
    let self_agent = match &actor.kind {
        ActorKind::Agent { agent_id, .. } => Some(agent_id.as_str()),
        ActorKind::Owner | ActorKind::Device => None,
    };
    let mission_id = opt_str(args, "mission_id")?;
    let target = default_target(daemon, actor, mission_id, None, None, None, self_agent);
    match action {
        "update" => {
            let expected_revision = req_u64(args, "expected_revision")?;
            let patch = scope_patch(args, actor)?;
            let receipt = daemon
                .submit(
                    actor,
                    v1::UpdateScopeRequest {
                        meta: build_meta(request_id, actor, target, expected_revision),
                        expected_revision,
                        patch: Some(patch),
                    },
                )
                .await?;
            Ok(receipt_to_json(&receipt))
        }
        "get" | "check_criteria" => {
            let scope = ReadScope::Scope {
                mission_id: target.mission_id.clone(),
                agent_id: target.entity_id.clone(),
            };
            let payload = if action == "get" {
                daemon
                    .read_sql_authorized(actor, scope, move |sql| {
                        plan_engine::scope::get_scope(sql, &target)
                    })
                    .await
                    .map(|scope| scope_json(&scope))?
            } else {
                daemon
                    .read_sql_authorized(actor, scope, move |sql| {
                        plan_engine::scope::check_scope_criteria(sql, &target)
                    })
                    .await
                    .map(|report| {
                        let list = |rows: &[v1::ScopeCriterion]| {
                            rows.iter().map(criterion_json).collect::<Vec<_>>()
                        };
                        json!({
                            "open": list(&report.open),
                            "verified": list(&report.verified),
                            "waived": list(&report.waived),
                            "complete": report.complete,
                        })
                    })?
            };
            Ok((payload, false))
        }
        other => Err(McpError::InvalidArgument(format!(
            "unknown scope_manage action {other:?}"
        ))),
    }
}

/// Compact lane state for leads: gate, review, verification, diffstat and finding counts.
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
                "diffstat": meta
                    .and_then(|m| m.attestation.as_ref())
                    .and_then(|a| a.diffstat)
                    .map(|d| json!({ "files": d.files, "added": d.added, "removed": d.removed })),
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
pub(in crate::mcp::tools) mod tests {
    use super::super::super::handlers::dispatch_tests::open_daemon;
    use super::super::super::*;
    use crate::fixture::ids;
    use crate::mcp::catalog::{Access, McpTool};

    /// A seeded agent with a minted token and its live pin, so `submit` and reads pass the actor fences.
    pub(in crate::mcp::tools) async fn live_agent(
        daemon: &AkortDaemon,
        agent_id: &str,
        role_key: &str,
    ) -> Actor {
        let pin = daemon
            .read(|state| state.get::<v1::Pin>(agent_id).map(|pin| pin.generation))
            .expect("seeded agent has a live pin");
        let minted = crate::mcp::McpTokenAuthority::new()
            .expect("authority")
            .mint_agent_token(
                daemon,
                crate::mcp::MintTokenSpec {
                    agent_id: agent_id.into(),
                    role_key: role_key.into(),
                    mission_id: ids::MISSION_LIVE.into(),
                    owner_epoch: 1,
                    pin_generation: pin,
                },
            )
            .await
            .expect("mint");
        Actor::agent(
            minted.token_id,
            agent_id,
            role_key,
            ids::MISSION_LIVE,
            1,
            pin,
        )
    }

    #[tokio::test]
    async fn scope_manage_update_get_and_check_criteria_round_trip() {
        let (daemon, dir) = open_daemon("scope-round-trip");
        let lead = live_agent(&daemon, ids::AGENT_LOCATION_STREAM, "lead").await;
        let call = |args: Value| {
            let (daemon, lead) = (daemon.clone(), lead.clone());
            async move {
                dispatch_mcp_tool(&daemon, &lead, McpTool::ScopeManage, Access::Subtree, &args)
                    .await
            }
        };
        let missing = call(json!({ "action": "get" }))
            .await
            .expect_err("no ledger");
        assert_eq!(missing.code(), "NOT_FOUND");
        let update = json!({
            "action": "update",
            "expected_revision": 0,
            "objective": "ship batching",
            "non_goals": ["replay"],
            "locked_decisions": ["one stream per courier"],
            "wave_entry": "wave 1 opened",
            "acceptance_criteria": [{ "id": "c1", "description": "batches flush" }],
        });
        let first = call(update.clone()).await.expect("update");
        assert_eq!(first["phase"], "completed", "{first}");
        assert_eq!(first["revision"], 1);
        let stale = call(update).await.expect("typed rejection");
        assert_eq!(stale["phase"], "rejected", "{stale}");
        assert_eq!(stale["issue"]["current_revision"], 1);

        let scope = call(json!({ "action": "get" })).await.expect("get");
        assert_eq!(scope["objective"], "ship batching");
        assert_eq!(scope["revision"], 1);
        assert_eq!(scope["agent_id"], ids::AGENT_LOCATION_STREAM);
        assert_eq!(scope["locked_decisions"], json!(["one stream per courier"]));
        assert_eq!(scope["wave_journal"][0]["summary"], "wave 1 opened");
        assert_eq!(scope["acceptance_criteria"][0]["status"], "open");

        let report = call(json!({ "action": "check_criteria" }))
            .await
            .expect("check");
        assert_eq!(report["complete"], false);
        assert_eq!(report["open"][0]["id"], "c1");
        assert_eq!(report["verified"], json!([]));

        let bad = call(json!({ "action": "update", "expected_revision": 1, "acceptance_criteria": [{ "id": "c1", "status": "done" }] }))
            .await
            .expect_err("bad status");
        assert_eq!(bad.code(), "INVALID_ARGUMENT");
        let unknown = call(json!({ "action": "get", "objective": "x" }))
            .await
            .expect_err("write keys are not read keys");
        assert_eq!(unknown.code(), "INVALID_ARGUMENT");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn scope_update_without_plan_edit_is_denied_via_mcp_and_submit() {
        let (daemon, dir) = open_daemon("scope-denied");
        let worker = live_agent(&daemon, ids::AGENT_OFFLINE_SUITE, "worker").await;
        let denied = dispatch_mcp_tool(
            &daemon,
            &worker,
            McpTool::ScopeManage,
            Access::ReadOnly,
            &json!({ "action": "update", "expected_revision": 0, "objective": "x" }),
        )
        .await
        .expect_err("read-only tier");
        assert_eq!(denied.code(), "PERMISSION_DENIED");
        let target = default_target(
            &daemon,
            &worker,
            None,
            None,
            None,
            None,
            Some(ids::AGENT_OFFLINE_SUITE),
        );
        let status = daemon
            .submit(
                &worker,
                v1::UpdateScopeRequest {
                    meta: build_meta(&akort_proto::new_request_id(), &worker, target, 0),
                    expected_revision: 0,
                    patch: Some(v1::LeadScopePatch {
                        objective: Some("x".into()),
                        ..Default::default()
                    }),
                },
            )
            .await
            .expect_err("gRPC path authorizes like MCP");
        assert_eq!(status.code(), tonic::Code::PermissionDenied, "{status:?}");
        assert!(status.message().contains("plan_edit"), "{status:?}");
        let read = dispatch_mcp_tool(
            &daemon,
            &worker,
            McpTool::ScopeManage,
            Access::ReadOnly,
            &json!({ "action": "get" }),
        )
        .await
        .expect_err("no plan_read for workers");
        assert_eq!(read.code(), "PERMISSION_DENIED");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plan_lane_inspect_reports_lane_state_with_diffstat_field() {
        let (daemon, dir) = open_daemon("lane-inspect");
        let payload = dispatch_mcp_tool(
            &daemon,
            &Actor::owner(),
            McpTool::PlanManage,
            Access::Full,
            &json!({ "action": "lane_inspect", "node_id": ids::NODE_LOCATION_STREAM }),
        )
        .await
        .expect("inspect");
        assert_eq!(payload["node_id"], ids::NODE_LOCATION_STREAM);
        assert!(payload.get("diffstat").is_some(), "{payload}");
        assert!(payload["gate"].get("eligible").is_some());
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
