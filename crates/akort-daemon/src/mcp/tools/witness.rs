// SPDX-License-Identifier: AGPL-3.0-only
//! F165 `red_before_green` evidence on `akort.lane_complete mark_done`; the witness lane replaces `record_red_before_green`.

use akort_proto::v1;

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RedBeforeGreenArgs {
    test_command: String,
    #[serde(default)]
    test_ids: Vec<String>,
    red_at_sha: String,
    red_exit_code: i32,
    red_output_digest: String,
    #[serde(default)]
    red_excerpt: String,
    green_at_sha: String,
    green_exit_code: i32,
    green_output_digest: String,
    #[serde(default)]
    green_excerpt: String,
}

pub(super) fn parse_red_before_green(raw: &Value) -> Result<v1::RedBeforeGreen, McpError> {
    let args = RedBeforeGreenArgs::deserialize(raw)
        .map_err(|error| McpError::InvalidArgument(format!("red_before_green: {error}")))?;
    let record = v1::RedBeforeGreen {
        test_command: args.test_command,
        test_ids: args.test_ids,
        red_at_sha: args.red_at_sha,
        red_exit_code: args.red_exit_code,
        red_output_digest: args.red_output_digest,
        red_excerpt: args.red_excerpt,
        green_at_sha: args.green_at_sha,
        green_exit_code: args.green_exit_code,
        green_output_digest: args.green_output_digest,
        green_excerpt: args.green_excerpt,
    };
    akort_proto::validate_red_before_green(&record)
        .map_err(|error| McpError::InvalidArgument(error.to_string()))?;
    Ok(record)
}

/// Persists the record as the node's `lane_completion_witnesses` row; refuses until the witness lane lands, so evidence is never dropped silently.
pub(super) async fn record_red_before_green(
    _daemon: &AkortDaemon,
    _actor: &Actor,
    _node_id: &str,
    _record: &v1::RedBeforeGreen,
) -> Result<(), McpError> {
    Err(not_served())
}
