//! S6 `ContainedGit` (B1): git in an Akort-owned private repo, run through B0, with limits before any object work.

use std::path::PathBuf;
use std::time::Duration;

use crate::error::DaemonError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLimits {
    pub memory_bytes: u64,
    pub pids: u32,
    pub command_timeout: Duration,
    pub fsize_bytes: u64,
    pub nofile: u64,
}

impl GitLimits {
    pub const MAX_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;
    pub const MAX_OBJECTS: u64 = 1_000_000;
    pub const MAX_EXPANDED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
}

/// Where one git invocation reads and writes; `git_dir` is never the user's repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainedGit {
    pub git_dir: PathBuf,
    pub work_tree: Option<PathBuf>,
    pub rw_dir: PathBuf,
    pub ro_dir: PathBuf,
    pub alternates: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
}

fn pending(op: &str) -> DaemonError {
    DaemonError::Containment(format!("contained git {op} not yet implemented"))
}

impl ContainedGit {
    pub async fn run(&self, _args: &[&str]) -> Result<GitOutput, DaemonError> {
        Err(pending("run"))
    }
}
