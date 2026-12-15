//! The `verify:<attempt_id>` outbox consumer: snapshot worktree, mutation proof, manifest spool.
// stub until Track C (C3)

use std::sync::Arc;

use crate::daemon::AkortDaemon;

use super::VerifyConfig;

/// Drains `verify:*` intents until daemon shutdown.
pub(crate) async fn run(_daemon: Arc<AkortDaemon>, _config: VerifyConfig) {}
