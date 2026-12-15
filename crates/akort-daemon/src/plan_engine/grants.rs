//! File-ownership grants: exclusive path locks per lane and their release.

use std::collections::BTreeSet;

use akort_proto::v1;
use akort_proto::v1::IssueCode;
use rusqlite::params;

use super::{MAX_GRANT_PATHS, canonical_path, live_node, lock_key, node_target};
use crate::clock::ts;
use crate::error::{invalid, issue, not_found, unsupported};
use crate::storage::{Accepted, Decision, Tx};

pub(crate) fn grant_files(tx: &mut Tx, request: &v1::GrantFilesRequest) -> Decision {
    let lane_id = node_target(&request.meta)?;
    live_node(tx, &lane_id)?;
    if request.batch_ref.is_some() {
        return Err(unsupported());
    }
    if request.repo_id.is_empty()
        || request.paths.is_empty()
        || request.paths.len() > MAX_GRANT_PATHS
    {
        return Err(invalid());
    }
    let mut paths = BTreeSet::new();
    for path in &request.paths {
        paths.insert(canonical_path(path).ok_or_else(invalid)?);
    }
    let conflicts: Vec<&v1::FileLock> = paths
        .iter()
        .filter_map(|path| tx.get::<v1::FileLock>(&lock_key(&request.repo_id, path)))
        .filter(|lock| lock.holder_lane_id != lane_id)
        .collect();
    if let Some(first) = conflicts.first() {
        return Err(issue(IssueCode::GateBlocked)
            .with_winner(first.r#ref.clone().unwrap_or_default())
            .with_count(conflicts.len() as u64));
    }
    let grant_id = tx.next_id("grant");
    let grant_ref = tx.make_ref("grants", &grant_id, 1);
    for path in paths {
        let key = lock_key(&request.repo_id, &path);
        if tx.get::<v1::FileLock>(&key).is_some() {
            continue;
        }
        let lock = v1::FileLock {
            r#ref: Some(tx.make_ref("file_locks", &key, 1)),
            repo_id: request.repo_id.clone(),
            canonical_path: path,
            holder_lane_id: lane_id.clone(),
            ownership_version: request.ownership_version,
            grant_ref: Some(grant_ref.clone()),
            acquired_at: Some(ts(tx.now)),
        };
        tx.put(lock);
    }
    Ok(Accepted::completed(1, Some(grant_ref)))
}

pub(super) fn unsettled_claims(
    sql: &rusqlite::Connection,
    node_ids: &[String],
) -> Result<u64, crate::error::Rejection> {
    let mut count = 0u64;
    for node_id in node_ids {
        let found: i64 = sql
            .query_row(
                "SELECT COUNT(*) FROM effect_ledger WHERE target_kind = 'plan_nodes' AND target_id = ?1 AND state = 'claimed'",
                params![node_id],
                |row| row.get(0),
            )
            .map_err(|_| issue(IssueCode::Unsupported))?;
        count += found as u64;
    }
    Ok(count)
}

pub(crate) fn release_files(tx: &mut Tx, request: &v1::ReleaseFilesRequest) -> Decision {
    let grant = request.grant_ref.clone().ok_or_else(invalid)?;
    let held: Vec<(String, String)> = tx
        .rows::<v1::FileLock>()
        .iter()
        .filter(|(_, lock)| lock.grant_ref.as_ref().is_some_and(|g| g.id == grant.id))
        .map(|(key, lock)| (key.clone(), lock.holder_lane_id.clone()))
        .collect();
    let Some((_, lane)) = held.first().cloned() else {
        return Err(not_found());
    };
    if unsettled_claims(tx.sql, std::slice::from_ref(&lane))? > 0 {
        return Err(issue(IssueCode::GateBlocked));
    }
    for (key, _) in held {
        tx.remove::<v1::FileLock>(&key);
    }
    Ok(Accepted::completed(grant.revision + 1, Some(grant)))
}
