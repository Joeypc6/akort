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
            reject_unknown_keys(
                item,
                &[
                    "id",
                    "description",
                    "status",
                    "evidence_ref",
                    "waived_by",
                    "reason",
                ],
            )?;
            let state = opt_str(item, "status")?
                .map(parse_criterion_state)
                .transpose()?
                .unwrap_or(v1::ScopeCriterionState::Open);
            let reason = opt_str(item, "reason")?.map(str::trim);
            if reason.is_some_and(str::is_empty) {
                return Err(McpError::InvalidArgument(
                    "criterion reason must be non-empty".into(),
                ));
            }
            let waiving = state == v1::ScopeCriterionState::Waived;
            if waiving && reason.is_none() {
                return Err(McpError::InvalidArgument(
                    "a waived criterion requires a reason".into(),
                ));
            }
            if opt_str(item, "waived_by")?.is_some_and(|by| by != actor.principal) {
                return Err(McpError::InvalidArgument(
                    "waived_by must be the calling principal".into(),
                ));
            }
            Ok(v1::ScopeCriterion {
                id: req_str(item, "id")?.to_owned(),
                description: opt_str(item, "description")?.unwrap_or_default().to_owned(),
                state: Some(state as i32),
                evidence_ref: opt_ref(item, "evidence_ref")?,
                waived_by: waiving.then(|| actor.principal.clone()),
                reason: reason.map(str::to_owned),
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

/// `akort.scope_manage`: the ledger of `agent_id` (default: the caller) in the caller's mission (or `mission_id`).
pub(in crate::mcp::tools) async fn dispatch_scope_manage(
    daemon: &AkortDaemon,
    actor: &Actor,
    action: &str,
    args: &Map<String, Value>,
    request_id: &str,
) -> Result<(Value, bool), McpError> {
    let mut allowed = vec!["action", "mission_id", "agent_id", "client_request_id"];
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
    let ledger_agent = opt_str(args, "agent_id")?.filter(|id| !id.is_empty());
    let target = default_target(
        daemon,
        actor,
        mission_id,
        None,
        None,
        None,
        ledger_agent.or(self_agent),
    );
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

    async fn scope_call(
        daemon: &AkortDaemon,
        actor: &Actor,
        access: Access,
        args: Value,
    ) -> Result<Value, McpError> {
        dispatch_mcp_tool(daemon, actor, McpTool::ScopeManage, access, &args).await
    }

    #[tokio::test]
    async fn scope_manage_agent_id_reaches_child_ledgers_and_denies_non_ancestors() {
        let (daemon, dir) = open_daemon("scope-agent-id");
        let coordinator = live_agent(&daemon, ids::AGENT_COORDINATOR, "coordinator").await;
        let parent = live_agent(&daemon, ids::AGENT_LOCATION_STREAM, "lead").await;
        crate::mcp::tools::tests::install_live_pin(&daemon, ids::AGENT_CLIENT).await;
        let sibling = live_agent(&daemon, ids::AGENT_CLIENT, "lead").await;
        let child = ids::AGENT_EVENTS;

        let update = scope_call(
            &daemon,
            &coordinator,
            Access::Full,
            json!({ "action": "update", "agent_id": child, "expected_revision": 0, "objective": "coordinator set" }),
        )
        .await
        .expect("coordinator updates child ledger");
        assert_eq!(update["phase"], "completed", "{update}");
        let read = |actor: &Actor, action: &'static str| {
            let (daemon, actor) = (daemon.clone(), actor.clone());
            async move {
                scope_call(
                    &daemon,
                    &actor,
                    Access::Subtree,
                    json!({ "action": action, "agent_id": child }),
                )
                .await
            }
        };
        assert_eq!(
            read(&coordinator, "get").await.expect("coordinator get")["objective"],
            "coordinator set"
        );
        assert_eq!(
            read(&parent, "get").await.expect("ancestor lead get")["agent_id"],
            child
        );
        assert_eq!(
            read(&parent, "check_criteria")
                .await
                .expect("ancestor check")["complete"],
            true
        );
        let parent_update = scope_call(
            &daemon,
            &parent,
            Access::Subtree,
            json!({ "action": "update", "agent_id": child, "expected_revision": 1, "objective": "lead set" }),
        )
        .await
        .expect("ancestor lead updates descendant ledger");
        assert_eq!(parent_update["phase"], "completed", "{parent_update}");

        for action in ["get", "check_criteria"] {
            let denied = read(&sibling, action).await.expect_err("sibling read");
            assert_eq!(denied.code(), "PERMISSION_DENIED", "{action}");
        }
        let denied = scope_call(
            &daemon,
            &sibling,
            Access::Subtree,
            json!({ "action": "update", "agent_id": child, "expected_revision": 2, "objective": "x" }),
        )
        .await
        .expect_err("sibling update");
        assert_eq!(denied.code(), "PERMISSION_DENIED");

        let own = scope_call(
            &daemon,
            &sibling,
            Access::Subtree,
            json!({ "action": "get" }),
        )
        .await;
        assert_eq!(own.expect_err("own ledger absent").code(), "NOT_FOUND");
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn scope_read_allows_descendant_reading_its_ancestor_line_over_grpc_path() {
        let (daemon, dir) = open_daemon("scope-ancestor-read");
        let coordinator = live_agent(&daemon, ids::AGENT_COORDINATOR, "coordinator").await;
        crate::mcp::tools::tests::install_live_pin(&daemon, ids::AGENT_ROUTE_REPLAY).await;
        let reviewer = live_agent(&daemon, ids::AGENT_ROUTE_REPLAY, "reviewer").await;
        let sibling = live_agent(&daemon, ids::AGENT_LOCATION_STREAM, "lead").await;
        let parent = ids::AGENT_MAP_VIEW;
        let set = scope_call(
            &daemon,
            &coordinator,
            Access::Full,
            json!({ "action": "update", "agent_id": parent, "expected_revision": 0, "objective": "parent scope" }),
        )
        .await
        .expect("seed");
        assert_eq!(set["phase"], "completed", "{set}");

        let reviewer_read = scope_call(
            &daemon,
            &reviewer,
            Access::ReadOnly,
            json!({ "action": "get", "agent_id": parent }),
        )
        .await
        .expect("child reviewer reads its parent lead's ledger");
        assert_eq!(reviewer_read["objective"], "parent scope");

        let target = default_target(&daemon, &sibling, None, None, None, None, Some(parent));
        for actor in [&reviewer, &sibling] {
            let scope = ReadScope::Scope {
                mission_id: target.mission_id.clone(),
                agent_id: target.entity_id.clone(),
            };
            let target = target.clone();
            let result = daemon
                .read_sql_authorized(actor, scope, move |sql| {
                    plan_engine::scope::get_scope(sql, &target)
                })
                .await;
            if std::ptr::eq(actor, &reviewer) {
                assert!(result.is_ok(), "{result:?}");
            } else {
                assert_eq!(
                    result.expect_err("sibling").code(),
                    tonic::Code::PermissionDenied
                );
            }
        }
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn criterion_waive_over_mcp_is_root_only_and_needs_a_reason() {
        let (daemon, dir) = open_daemon("scope-waive");
        let root = live_agent(&daemon, ids::AGENT_COORDINATOR, "coordinator").await;
        let lead = live_agent(&daemon, ids::AGENT_LOCATION_STREAM, "lead").await;
        let waive = |reason: Value| {
            json!({
                "action": "update",
                "expected_revision": 0,
                "acceptance_criteria": [{ "id": "c1", "status": "waived", "waived_by": null, "reason": reason }],
            })
        };

        let denied = scope_call(&daemon, &lead, Access::Subtree, waive(json!("not needed")))
            .await
            .expect("typed rejection");
        assert_eq!(denied["phase"], "rejected", "{denied}");
        assert!(
            denied["issue"]["code"]
                .as_str()
                .is_some_and(|c| c.contains("PERMISSION_DENIED")),
            "{denied}"
        );

        for bad in [json!(""), json!("   "), Value::Null] {
            let err = scope_call(&daemon, &root, Access::Full, {
                let mut args = waive(bad);
                args["agent_id"] = json!(ids::AGENT_LOCATION_STREAM);
                args
            })
            .await
            .expect_err("reason required");
            assert_eq!(err.code(), "INVALID_ARGUMENT");
        }
        let spoof = scope_call(&daemon, &root, Access::Full, json!({
            "action": "update", "agent_id": ids::AGENT_LOCATION_STREAM, "expected_revision": 0,
            "acceptance_criteria": [{ "id": "c1", "status": "waived", "waived_by": "someone-else", "reason": "r" }],
        }))
        .await
        .expect_err("waived_by must be the caller");
        assert_eq!(spoof.code(), "INVALID_ARGUMENT");

        let mut ok = waive(json!("superseded by c2"));
        ok["agent_id"] = json!(ids::AGENT_LOCATION_STREAM);
        ok["acceptance_criteria"][0]["waived_by"] = json!(root.principal);
        let waived = scope_call(&daemon, &root, Access::Full, ok)
            .await
            .expect("root waives");
        assert_eq!(waived["phase"], "completed", "{waived}");
        let report = scope_call(
            &daemon,
            &root,
            Access::Full,
            json!({ "action": "check_criteria", "agent_id": ids::AGENT_LOCATION_STREAM }),
        )
        .await
        .expect("check");
        assert_eq!(report["waived"][0]["reason"], "superseded by c2");
        assert_eq!(report["waived"][0]["waived_by"], json!(root.principal));
        assert_eq!(report["complete"], true);
        daemon.shutdown();
        let _ = std::fs::remove_dir_all(dir);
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
