//! S6 op S slots (B4): persistent `pool-<n>/` worktrees with `slot.git` alternates onto the mirror.

use std::path::PathBuf;

use crate::error::DaemonError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub index: u32,
    pub path: PathBuf,
    pub slot_git: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreePool {
    pub root: PathBuf,
    pub mirror: PathBuf,
    pub capacity: u32,
}

fn pending(op: &str) -> DaemonError {
    DaemonError::Containment(format!("worktree pool {op} not yet implemented"))
}

impl WorktreePool {
    pub async fn acquire(
        &self,
        _dispatch_id: &str,
        _staging_sha: &str,
    ) -> Result<Slot, DaemonError> {
        Err(pending("acquire"))
    }

    /// GC only after the S7 exit proof for the slot's process.
    pub async fn release(&self, _slot: Slot) -> Result<(), DaemonError> {
        Err(pending("release"))
    }
}
