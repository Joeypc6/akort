//! Boot reaps exactly the git run cgroups no ledger row names; needs exclusive delegated cgroup v2.
#![cfg(all(target_os = "linux", feature = "mesh-test-hooks"))]

mod common;
#[path = "support/lane_gate.rs"]
mod lane_gate;

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use akort_daemon::mesh::failpoint::Point;
use akort_daemon::mesh::lane_process::{self, CgroupRoot};
use akort_daemon::v1;
use lane_gate::{Gate, commit_script};

/// A process parked in a run cgroup; killed on drop so a failed assertion never strands it in the test scope.
struct Occupant(Child);

impl Drop for Occupant {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn occupied(path: &Path) -> Occupant {
    std::fs::create_dir(path).expect("cgroup");
    let child = Command::new("/bin/sleep")
        .arg("600")
        .spawn()
        .expect("sleep");
    std::fs::write(path.join("cgroup.procs"), child.id().to_string()).expect("join");
    Occupant(child)
}

fn run(name: &str) -> PathBuf {
    let id = uuid::Uuid::now_v7().simple();
    CgroupRoot::ensure()
        .expect("delegated cgroup v2")
        .runs
        .join(format!("run-{name}{id}"))
}

#[tokio::test]
#[ignore = "needs exclusive delegated cgroup; run via the systemd-run runner in tests/bundle_security_containment.rs"]
async fn a_boot_after_cutover_reaps_unledgered_git_runs_and_nothing_else() {
    let mut gate = Gate::new("true").await;
    let live_git = run("git-");
    let mut live_child = occupied(&live_git);
    let empty_git = run("git-claim-");
    std::fs::create_dir(&empty_git).expect("cgroup");
    let control = run("ctl-");
    let control_child = occupied(&control);

    gate.restart_peer().await;

    assert!(!live_git.exists(), "an orphan git run survived boot");
    assert!(!empty_git.exists(), "an emptied git run survived boot");
    let status = live_child.0.try_wait().expect("try_wait");
    assert_eq!(status.and_then(|s| s.signal()), Some(9), "{status:?}");
    assert!(control.exists(), "boot reaped a run that is not git");
    drop(control_child);
    std::fs::remove_dir(&control).expect("rmdir control");
}

#[tokio::test]
#[ignore = "needs exclusive delegated cgroup; run via the systemd-run runner in tests/bundle_security_containment.rs"]
async fn a_ledgered_promotion_cgroup_survives_a_boot_whose_recovery_failed() {
    let mut gate = Gate::new(&commit_script("new.txt")).await;
    gate.a
        .daemon
        .mesh()
        .failpoints()
        .crash(Point::PromotionAfterReserve);
    let first = gate.dispatch_rpc("lane-1").await;
    gate.until_origin(&first.dispatch_id, "promotion_state = 'reserved'")
        .await;

    let ledgered = run("git-");
    let ledgered_child = occupied(&ledgered);
    let orphan = run("git-");
    let _orphan_child = occupied(&orphan);
    let pid = i32::try_from(ledgered_child.0.id()).expect("pid");
    let start = lane_process::start_identity(pid).expect("start identity");
    let boot = gate.a.daemon.mesh().clock().boot_id();
    let (id, path) = (
        first.dispatch_id.clone(),
        ledgered.to_string_lossy().into_owned(),
    );
    gate.a
        .daemon
        .host(move |tx| {
            tx.sql()
                .execute(
                    "UPDATE remote_dispatches SET promotion_cgroup_path = ?1, promotion_shim_pid = ?2,
                       promotion_start_identity = ?3, promotion_boot_id = ?4, promotion_proc_state = 'running',
                       promotion_exited_at_ms = NULL
                     WHERE dispatch_id = ?5",
                    rusqlite::params![path, pid, start, boot, id],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::InvalidArgument))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("a promotion git run the ledger owns");

    let away = gate.repo.with_extension("away");
    std::fs::rename(&gate.repo, &away).expect("repo away");
    gate.restart_origin().await;
    assert!(!orphan.exists(), "an orphan git run survived boot");
    assert!(
        ledgered.exists(),
        "boot reaped a cgroup its promotion row still owns"
    );

    drop(ledgered_child);
    std::fs::rename(&away, &gate.repo).expect("repo back");
    gate.restart_origin().await;
    gate.until_origin(
        &first.dispatch_id,
        "state = 'completed' AND promotion_state = 'committed'",
    )
    .await;
    assert!(
        !ledgered.exists(),
        "recovery removes the cgroup it proved empty"
    );
}
