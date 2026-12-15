//! Project docs under `<repo>/.akort/docs/`: atomic upsert, SQLite/FTS5 index, staleness, disk-wins reconcile.
// stub until Track D (D3)
#![allow(dead_code)]

use std::sync::Arc;

use akort_proto::v1;
use tonic::Status;

use crate::daemon::AkortDaemon;
use crate::error::unsupported;
use crate::mcp::preamble::{DocHint, DocHintSource};
use crate::storage::{Decision, Tx};

pub mod index;
pub mod stale;

pub use index::{for_files, index, list_stale, read, search};

/// `DocsService.Upsert`: validate, index in the tx, then atomically write the Markdown file last.
pub fn upsert(_tx: &mut Tx, _request: &v1::DocsUpsertRequest) -> Decision {
    Err(unsupported())
}

/// `DocsService.MarkVerified`: re-validates sha256 and records `last_verified_commit`.
pub fn mark_verified(_tx: &mut Tx, _request: &v1::DocsMarkVerifiedRequest) -> Decision {
    Err(unsupported())
}

/// `DocsService.RebuildIndex`: re-indexes `.akort/docs/**` and configured external roots.
pub fn rebuild_index(_tx: &mut Tx, _request: &v1::DocsRebuildIndexRequest) -> Decision {
    Err(unsupported())
}

/// `DocsService.SetProjectRepo` (OwnerOnly): binds a project to an absolute, non-symlinked git root.
pub fn set_project_repo(_tx: &mut Tx, _request: &v1::SetProjectRepoRequest) -> Decision {
    Err(unsupported())
}

/// Boot/maintenance: disk is the source of truth; reindex mismatched files and drop stale temp files.
pub async fn reconcile(_daemon: &AkortDaemon) -> Result<(), Status> {
    Ok(())
}

/// Turn-1 doc hints from the docs index.
pub struct DocHints {
    daemon: Arc<AkortDaemon>,
}

impl DocHints {
    pub fn new(daemon: Arc<AkortDaemon>) -> Self {
        Self { daemon }
    }
}

impl DocHintSource for DocHints {
    fn matching_doc_ids(&self, _agent_id: &str, _files: &[String]) -> Vec<DocHint> {
        Vec::new()
    }
}
