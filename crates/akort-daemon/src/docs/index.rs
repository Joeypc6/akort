//! Read side of the docs index; runs under `read_sql` after authz.
// stub until Track D (D3)

use akort_proto::v1;
use rusqlite::Connection;

use crate::error::{DaemonError, unsupported};

/// `DocsService.Index`: doc metadata, paged.
pub fn index(
    _sql: &Connection,
    _request: &v1::DocsIndexRequest,
) -> Result<v1::DocsIndexResponse, DaemonError> {
    Err(unsupported().into())
}

/// `DocsService.ForFiles`: prefix-matched metadata, at most 32 rows plus `truncated`.
pub fn for_files(
    _sql: &Connection,
    _request: &v1::DocsForFilesRequest,
) -> Result<v1::DocsForFilesResponse, DaemonError> {
    Err(unsupported().into())
}

/// `DocsService.Search`: FTS5 bm25 section hits, at most 10 per page.
pub fn search(
    _sql: &Connection,
    _request: &v1::DocsSearchRequest,
) -> Result<v1::DocsSearchResponse, DaemonError> {
    Err(unsupported().into())
}

/// `DocsService.Read`: body up to 1,200 tokens, otherwise the TOC.
pub fn read(
    _sql: &Connection,
    _request: &v1::DocsReadRequest,
) -> Result<v1::DocsReadResponse, DaemonError> {
    Err(unsupported().into())
}

/// `DocsService.ListStale`: docs whose owned paths changed since `last_verified_commit`.
pub fn list_stale(
    _sql: &Connection,
    _request: &v1::DocsListStaleRequest,
) -> Result<v1::DocsListStaleResponse, DaemonError> {
    Err(unsupported().into())
}
