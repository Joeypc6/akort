//! S6 bundle quarantine (B2): A-checks, A→B import, recovery states, origin `<imp>.git` and pack publish.

use std::path::PathBuf;

use super::{QuarantineDirection, QuarantineState};
use crate::error::DaemonError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptKey {
    pub dispatch_id: String,
    pub attempt_id: String,
    pub direction: QuarantineDirection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quarantined {
    pub key: AttemptKey,
    pub state: QuarantineState,
    pub tip_sha: Option<String>,
    pub staging_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineRequest {
    pub key: AttemptKey,
    pub bundle: PathBuf,
    pub mirror: PathBuf,
    pub advertised_ref: String,
}

/// Held across op B so one repo never has two importers.
#[derive(Debug)]
pub struct MirrorLock {
    pub mirror: PathBuf,
}

fn pending(op: &str) -> DaemonError {
    DaemonError::QuarantineRejected(format!("quarantine {op} not yet implemented"))
}

pub async fn quarantine(_request: &QuarantineRequest) -> Result<Quarantined, DaemonError> {
    Err(pending("quarantine"))
}

/// Origin return: imports into a private `<imp>.git`, then publishes `.pack`/`.idx` into the user's repo by copy.
pub async fn publish_return(
    _staged: &Quarantined,
    _user_objects: PathBuf,
) -> Result<(), DaemonError> {
    Err(pending("publish_return"))
}
