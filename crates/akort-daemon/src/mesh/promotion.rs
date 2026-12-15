//! S6/S8 promotion (B6): Reserved → CAS `update-ref` → conditional Committed, with cancel-after-CAS rollback.

use std::path::PathBuf;

use super::PromotionState;
use crate::error::DaemonError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionRequest {
    pub dispatch_id: String,
    pub repo: PathBuf,
    pub target_ref: String,
    pub expected_old: String,
    pub candidate: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionOutcome {
    Committed,
    RolledBack,
    Refused(PromotionState),
}

fn pending(op: &str) -> DaemonError {
    DaemonError::Containment(format!("promotion {op} not yet implemented"))
}

pub async fn promote(_request: &PromotionRequest) -> Result<PromotionOutcome, DaemonError> {
    Err(pending("promote"))
}

/// Settles `reserved` rows at boot, only after the S7 exit proof of the promotion git process.
pub async fn settle_reserved(
    _dispatch_ids: &[String],
) -> Result<Vec<PromotionOutcome>, DaemonError> {
    Err(pending("settle_reserved"))
}
