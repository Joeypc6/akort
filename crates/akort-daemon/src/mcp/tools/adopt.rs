// SPDX-License-Identifier: AGPL-3.0-only
//! Extension point for `akort.plan_manage` action `adopt`; the adopt lane replaces `adopt_agent`.

use super::*;

#[allow(dead_code, reason = "read by the adopt lane")]
pub(super) struct AdoptArgs<'a> {
    pub agent_id: &'a str,
    pub node_id: &'a str,
    pub plan_id: &'a str,
    pub mission_id: Option<&'a str>,
    pub request_id: &'a str,
}

pub(super) async fn dispatch_adopt(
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
            "node_id",
            "plan_id",
            "mission_id",
            "client_request_id",
        ],
    )?;
    let adopt = AdoptArgs {
        agent_id: req_str(args, "agent_id")?,
        node_id: req_str(args, "node_id")?,
        plan_id: req_str(args, "plan_id")?,
        mission_id: opt_str(args, "mission_id")?,
        request_id,
    };
    adopt_agent(daemon, actor, adopt).await
}

/// Binds a running agent to a PENDING or READY node; not served until the adopt lane lands.
async fn adopt_agent(
    _daemon: &AkortDaemon,
    _actor: &Actor,
    _args: AdoptArgs<'_>,
) -> Result<(Value, bool), McpError> {
    Err(not_served())
}
