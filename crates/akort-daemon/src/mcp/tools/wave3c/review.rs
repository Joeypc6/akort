//! Wave 3C review submission.

use super::super::*;

pub(in crate::mcp::tools) async fn dispatch_review_submit(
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
