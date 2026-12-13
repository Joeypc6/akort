#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use akort_daemon::clock::ManualClock;
use akort_daemon::fixture::{at, ids};
use akort_daemon::v1;
use akort_daemon::{Actor, AkortDaemon, DaemonConfig};

/// Isolated state directory removed on drop.
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("akortd-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&path).expect("create test dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(at(10, 50)))
}

pub fn open_seeded(dir: &TestDir, clock: Arc<ManualClock>) -> Arc<AkortDaemon> {
    AkortDaemon::open(
        DaemonConfig::new(dir.path())
            .with_clock(clock)
            .with_atlas_seed(),
    )
    .expect("open seeded daemon")
}

pub fn open_plain(dir: &TestDir, env: &str, clock: Arc<ManualClock>) -> Arc<AkortDaemon> {
    AkortDaemon::open(
        DaemonConfig::new(dir.path())
            .with_environment(env, env)
            .with_clock(clock),
    )
    .expect("open daemon")
}

pub fn owner() -> Actor {
    Actor::owner()
}

pub fn rid() -> String {
    akort_proto::new_request_id()
}

pub fn target(env: &str) -> v1::Target {
    v1::Target {
        environment_id: env.to_owned(),
        ..Default::default()
    }
}

pub fn local() -> v1::Target {
    target(ids::ENV_LOCAL)
}

pub fn meta(target: v1::Target, expected_revision: u64) -> Option<v1::CommandMeta> {
    Some(v1::CommandMeta {
        client_request_id: rid(),
        target: Some(target),
        expected_revision,
        device_id: "desktop".to_owned(),
    })
}

pub fn node(id: &str) -> v1::Target {
    v1::Target {
        node_id: Some(id.to_owned()),
        ..local()
    }
}

pub fn entity(id: &str) -> v1::Target {
    v1::Target {
        entity_id: Some(id.to_owned()),
        ..local()
    }
}

pub fn mission(id: &str) -> v1::Target {
    v1::Target {
        mission_id: Some(id.to_owned()),
        ..local()
    }
}

pub fn phase(receipt: &v1::Receipt) -> v1::ReceiptPhase {
    v1::ReceiptPhase::try_from(receipt.phase.expect("phase")).expect("known phase")
}

pub fn issue(receipt: &v1::Receipt) -> Option<v1::IssueCode> {
    receipt
        .issue
        .as_ref()
        .and_then(|issue| issue.code)
        .and_then(|code| v1::IssueCode::try_from(code).ok())
}

pub fn blocker_count(receipt: &v1::Receipt) -> u64 {
    receipt
        .issue
        .as_ref()
        .and_then(|issue| issue.blocker_count)
        .unwrap_or_default()
}

pub fn assert_accepted(receipt: &v1::Receipt) {
    assert!(
        matches!(
            phase(receipt),
            v1::ReceiptPhase::Accepted | v1::ReceiptPhase::Completed
        ),
        "expected acceptance, got {receipt:?}"
    );
}

pub fn assert_rejected(receipt: &v1::Receipt, code: v1::IssueCode) {
    assert_eq!(phase(receipt), v1::ReceiptPhase::Rejected, "{receipt:?}");
    assert_eq!(issue(receipt), Some(code), "{receipt:?}");
}

/// Counts rows in the daemon's own SQLite file through a separate read-only connection.
pub fn count(daemon: &AkortDaemon, sql: &str) -> i64 {
    let conn = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open ledger");
    conn.query_row(sql, [], |row| row.get(0))
        .expect("count query")
}

pub fn node_revision(daemon: &AkortDaemon, id: &str) -> u64 {
    daemon.read(|s| {
        s.get::<v1::PlanNode>(id)
            .map(|n| n.revision)
            .expect("live node")
    })
}

pub fn finding_revision(daemon: &AkortDaemon, id: &str) -> u64 {
    daemon.read(|s| {
        s.get::<v1::Finding>(id)
            .and_then(|f| f.r#ref.as_ref().map(|r| r.revision))
            .expect("finding")
    })
}

pub fn shutdown(daemon: Arc<AkortDaemon>) {
    daemon.shutdown();
    drop(daemon);
}
