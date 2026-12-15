//! B8 · Pattern B remote commands: `ExecReserved` before exec, leases, logs gated by `read_proof`.

use std::pin::Pin;
use std::sync::Arc;

use tokio_stream::Stream;

use super::ConnCtx;
use crate::daemon::AkortDaemon;
use crate::error::DaemonError;
use crate::v1;

pub type LogStream =
    Pin<Box<dyn Stream<Item = Result<v1::LogChunk, DaemonError>> + Send + 'static>>;

/// Commits `ExecReserved` through the receipt ledger before exec; a retry never re-execs.
pub async fn run_remote_command(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::RunRemoteCommandRequest,
) -> Result<v1::Receipt, DaemonError> {
    Err(DaemonError::Unsupported("run_remote_command".into()))
}

pub async fn stream_remote_command_logs(
    _daemon: &Arc<AkortDaemon>,
    _ctx: &ConnCtx,
    _request: v1::RemoteCommandLogRequest,
) -> Result<LogStream, DaemonError> {
    Err(DaemonError::Unsupported(
        "stream_remote_command_logs".into(),
    ))
}
