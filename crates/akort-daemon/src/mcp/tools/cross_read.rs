// SPDX-License-Identifier: AGPL-3.0-only
//! `akort.subtree_read` action `read_transcript`: validated bounds, then the cross-read lane's extension points.

use akort_proto::v1;

use super::*;

pub(super) enum TranscriptTarget<'a> {
    Agent(&'a str),
    Thread(&'a str),
}

impl TranscriptTarget<'_> {
    fn id(&self) -> &str {
        match self {
            Self::Agent(id) | Self::Thread(id) => id,
        }
    }
}

pub(super) async fn dispatch_read_transcript(
    daemon: &AkortDaemon,
    actor: &Actor,
    args: &Map<String, Value>,
) -> Result<(Value, bool), McpError> {
    use v1::transcript_read_bounds::Start;
    reject_unknown_keys(
        args,
        &[
            "agent_id",
            "thread_id",
            "after_ordinal",
            "tail",
            "max_tokens",
            "max_items",
        ],
    )?;
    let target = match (opt_str(args, "agent_id")?, opt_str(args, "thread_id")?) {
        (Some(agent), None) => TranscriptTarget::Agent(agent),
        (None, Some(thread)) => TranscriptTarget::Thread(thread),
        _ => {
            return Err(McpError::InvalidArgument(
                "exactly one of agent_id and thread_id is required".into(),
            ));
        }
    };
    let start = match (opt_u64(args, "after_ordinal")?, opt_u32(args, "tail")?) {
        (Some(_), Some(_)) => {
            return Err(McpError::InvalidArgument(
                "after_ordinal and tail are mutually exclusive".into(),
            ));
        }
        (Some(ordinal), None) => Some(Start::AfterOrdinal(ordinal)),
        (None, Some(tail)) => Some(Start::Tail(tail)),
        (None, None) => None,
    };
    let bounds = v1::TranscriptReadBounds {
        start,
        max_tokens: opt_u32(args, "max_tokens")?,
        max_items: opt_u32(args, "max_items")?,
    };
    akort_proto::validate_transcript_read(&bounds)
        .map_err(|error| McpError::InvalidArgument(error.to_string()))?;
    let thread_id = authorize_cross_mission_read(daemon, actor, &target).await?;
    read_authorized_transcript(daemon, &thread_id, &bounds).await
}

/// Resolves `target` to its canonical thread id if `actor` may read it, never via the unauthenticated `AkortDaemon::read`; denies until the cross-read lane lands.
async fn authorize_cross_mission_read(
    _daemon: &AkortDaemon,
    _actor: &Actor,
    target: &TranscriptTarget<'_>,
) -> Result<String, McpError> {
    Err(McpError::PermissionDenied(format!(
        "transcript of {:?} is not readable by this caller",
        target.id()
    )))
}

/// Returns one page and its `next_after_ordinal` for an authorized thread.
async fn read_authorized_transcript(
    _daemon: &AkortDaemon,
    _thread_id: &str,
    _bounds: &v1::TranscriptReadBounds,
) -> Result<(Value, bool), McpError> {
    Err(not_served())
}
