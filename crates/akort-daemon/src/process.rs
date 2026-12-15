//! Process identity, liveness and runtime resource leases (compile, cargo-build, gpu) per host.

use std::path::{Path, PathBuf};

use akort_proto::v1;
use akort_proto::v1::IssueCode;

use crate::clock::ts;
use crate::error::{invalid, issue, not_found, revision_conflict};
use crate::mission::required;
use crate::plan_engine::canonical_path;
use crate::state::{ResourceMeta, ref_id};
use crate::storage::{Accepted, Decision, Tx};

/// Host-local runtime resources: `compile` is a two-slot semaphore, the others are exclusive.
pub const DEFAULT_RESOURCES: &[(&str, u32)] = &[("compile", 2), ("cargo-build", 1), ("gpu", 1)];

fn resource(tx: &mut Tx, key: &str) -> Result<ResourceMeta, crate::error::Rejection> {
    if let Some(meta) = tx.internal_ref().resources.get(key) {
        return Ok(meta.clone());
    }
    let capacity = DEFAULT_RESOURCES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, capacity)| *capacity)
        .ok_or_else(invalid)?;
    let meta = ResourceMeta {
        capacity,
        ..Default::default()
    };
    tx.internal().resources.insert(key.to_owned(), meta.clone());
    Ok(meta)
}

fn used(tx: &Tx, key: &str) -> u32 {
    tx.rows::<v1::Lease>()
        .values()
        .filter(|lease| lease.resource_key == key && lease.environment_id == tx.env)
        .map(|lease| lease.slots)
        .sum()
}

fn grant(tx: &mut Tx, key: &str, holder: &str, slots: u32) -> v1::Lease {
    let fence = {
        let meta = tx.internal().resources.entry(key.to_owned()).or_default();
        meta.fence += 1;
        meta.fence
    };
    let id = tx.next_id("lease");
    let lease = v1::Lease {
        r#ref: Some(tx.make_ref("leases", &id, fence)),
        environment_id: tx.env.to_owned(),
        resource_key: key.to_owned(),
        slots,
        holder_id: holder.to_owned(),
        fence,
        acquired_at: Some(ts(tx.now)),
        revoking: false,
    };
    tx.put(lease.clone());
    lease
}

/// Wakes waiters in FIFO order while capacity allows; a waiter that does not fit blocks those behind it.
fn promote_waiters(tx: &mut Tx, key: &str) {
    let mut waiting: Vec<v1::Waiter> = tx
        .rows::<v1::Waiter>()
        .values()
        .filter(|waiter| waiter.resource_key == key && waiter.environment_id == tx.env)
        .cloned()
        .collect();
    waiting.sort_by_key(|waiter| waiter.position);
    let capacity = tx
        .internal_ref()
        .resources
        .get(key)
        .map(|meta| meta.capacity)
        .unwrap_or_default();
    for waiter in waiting {
        if used(tx, key) + waiter.slots > capacity {
            break;
        }
        tx.remove::<v1::Waiter>(&ref_id(&waiter.r#ref));
        grant(tx, key, &waiter.holder_id, waiter.slots);
    }
}

pub(crate) fn acquire_lease(tx: &mut Tx, request: &v1::AcquireLeaseRequest) -> Decision {
    if request.resource_key.is_empty() || request.holder_id.is_empty() || request.slots == 0 {
        return Err(invalid());
    }
    if crate::plan_engine::is_node_archived(tx.sql, &request.holder_id)? {
        return Err(issue(IssueCode::GateBlocked));
    }
    let meta = resource(tx, &request.resource_key)?;
    if request.slots > meta.capacity {
        return Err(invalid());
    }
    if let Some(existing) = tx.rows::<v1::Lease>().values().find(|lease| {
        lease.resource_key == request.resource_key && lease.holder_id == request.holder_id
    }) {
        return Ok(Accepted::completed(existing.fence, existing.r#ref.clone()));
    }
    let queue_empty = !tx
        .rows::<v1::Waiter>()
        .values()
        .any(|waiter| waiter.resource_key == request.resource_key);
    if queue_empty && used(tx, &request.resource_key) + request.slots <= meta.capacity {
        let lease = grant(tx, &request.resource_key, &request.holder_id, request.slots);
        return Ok(Accepted::completed(lease.fence, lease.r#ref));
    }
    let position = {
        let meta = tx
            .internal()
            .resources
            .entry(request.resource_key.clone())
            .or_default();
        meta.waiter_seq += 1;
        meta.waiter_seq
    };
    let id = tx.next_id("waiter");
    let waiter = v1::Waiter {
        r#ref: Some(tx.make_ref("waiters", &id, 1)),
        environment_id: tx.env.to_owned(),
        resource_key: request.resource_key.clone(),
        slots: request.slots,
        holder_id: request.holder_id.clone(),
        position,
        queued_at: Some(ts(tx.now)),
    };
    let result = waiter.r#ref.clone();
    tx.put(waiter);
    Ok(Accepted::intent(0, result))
}

fn take_lease(
    tx: &mut Tx,
    lease_id: &str,
    fence: u64,
) -> Result<v1::Lease, crate::error::Rejection> {
    let lease = tx
        .get::<v1::Lease>(lease_id)
        .cloned()
        .ok_or_else(not_found)?;
    if lease.fence != fence {
        return Err(revision_conflict(lease.fence));
    }
    tx.remove::<v1::Lease>(lease_id);
    Ok(lease)
}

pub(crate) fn release_lease(tx: &mut Tx, request: &v1::ReleaseLeaseRequest) -> Decision {
    let lease = take_lease(tx, &request.lease_id, request.fence)?;
    promote_waiters(tx, &lease.resource_key);
    Ok(Accepted::completed(lease.fence, lease.r#ref))
}

pub(crate) fn cancel_wait(tx: &mut Tx, request: &v1::CancelWaitRequest) -> Decision {
    let waiter = tx
        .remove::<v1::Waiter>(&request.waiter_id)
        .ok_or_else(not_found)?;
    promote_waiters(tx, &waiter.resource_key);
    Ok(Accepted::completed(waiter.position, waiter.r#ref))
}

/// Operator-confirmed revocation; the fence advances on regrant so the old holder's claims go stale.
pub(crate) fn force_release(tx: &mut Tx, request: &v1::ForceReleaseRequest) -> Decision {
    let confirmation = request.confirmation_ref.clone().ok_or_else(invalid)?;
    if confirmation.id.is_empty() {
        return Err(invalid());
    }
    let lease = take_lease(tx, &request.lease_id, request.fence)?;
    tx.enqueue(
        format!("revoke:{}:{}", request.lease_id, request.fence),
        "lease_revocation",
        ("leases", &request.lease_id),
        Vec::new(),
    );
    promote_waiters(tx, &lease.resource_key);
    Ok(Accepted::completed(lease.fence, lease.r#ref))
}

pub(crate) fn register_process(
    tx: &mut Tx,
    process: v1::OwnedProcess,
) -> Result<(), crate::error::Rejection> {
    if process.start_identity.is_empty() || ref_id(&process.r#ref).is_empty() {
        return Err(invalid());
    }
    tx.put(process);
    Ok(())
}

/// Records the kill intent only for a verified handle with a matching start identity; the signal is
/// sent by the effect worker after commit, never inferred from a process name.
pub(crate) fn kill_process(tx: &mut Tx, request: &v1::KillProcessRequest) -> Decision {
    let process_ref = request.process_ref.clone().ok_or_else(invalid)?;
    let process = tx
        .get::<v1::OwnedProcess>(&process_ref.id)
        .cloned()
        .ok_or_else(not_found)?;
    if process.environment_id != tx.env {
        return Err(issue(IssueCode::OwnershipUncertain));
    }
    if required(Some(&request.start_identity))? != process.start_identity {
        return Err(issue(IssueCode::GateBlocked));
    }
    tx.enqueue(
        format!("kill:{}:{}", process_ref.id, process.start_identity),
        "kill_process",
        ("processes", &process_ref.id),
        process.pid.to_le_bytes().to_vec(),
    );
    Ok(Accepted::intent(1, process.r#ref))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Exited,
    /// The PID now names a different process than the captured start identity.
    Reused,
    /// The host could not prove either way (unreadable or malformed `/proc`, no procfs); never treat as exit.
    Unknown,
}

/// Captured process identity seam; only verified handles may be quiesced or reaped.
pub trait ProcessHost: Send + Sync {
    fn inspect(&self, pid: u32, start_identity: &str) -> Liveness;
}

/// Linux `/proc` identity `procfs:<boot_id>:<start ticks>`; ticks (field 22 of `/proc/<pid>/stat`) alone repeat across reboots.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcfsHost;

const PROCFS_IDENTITY_PREFIX: &str = "procfs:";

impl ProcfsHost {
    pub fn start_identity(pid: u32) -> Option<String> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_comm = stat.rsplit_once(')')?.1;
        let start = after_comm.split_whitespace().nth(19)?;
        Some(format!(
            "{PROCFS_IDENTITY_PREFIX}{}:{start}",
            Self::boot_id()?
        ))
    }

    /// This boot's `/proc/sys/kernel/random/boot_id`.
    pub fn boot_id() -> Option<String> {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(id.trim().to_owned()).filter(|id| !id.is_empty())
    }

    /// The boot a recorded identity was captured on; `None` for legacy tick-only or foreign identities.
    fn recorded_boot(start_identity: &str) -> Option<&str> {
        let (boot, ticks) = start_identity
            .strip_prefix(PROCFS_IDENTITY_PREFIX)?
            .split_once(':')?;
        (!boot.is_empty() && !ticks.is_empty()).then_some(boot)
    }
}

impl ProcfsHost {
    /// Only `ESRCH` from a signal-0 probe proves the PID is gone; every other answer is unproven.
    #[cfg(unix)]
    fn pid_absent(pid: u32) -> bool {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
    }

    #[cfg(not(unix))]
    fn pid_absent(_pid: u32) -> bool {
        false
    }

    fn classify(found: Option<String>, start_identity: &str, pid_absent: bool) -> Liveness {
        match found {
            Some(found) if found == start_identity => Liveness::Alive,
            Some(_) => Liveness::Reused,
            None if pid_absent => Liveness::Exited,
            None => Liveness::Unknown,
        }
    }
}

impl ProcessHost for ProcfsHost {
    fn inspect(&self, pid: u32, start_identity: &str) -> Liveness {
        let Some(recorded_boot) = Self::recorded_boot(start_identity) else {
            return Liveness::Unknown;
        };
        match Self::boot_id() {
            Some(boot) if boot != recorded_boot => return Liveness::Exited,
            Some(_) => {}
            None => return Liveness::Unknown,
        }
        let found = Self::start_identity(pid);
        let absent = found.is_none() && Self::pid_absent(pid);
        Self::classify(found, start_identity, absent)
    }
}

/// Umbrella worktree layout: one durable checkout per (repository, lane) under the host root.
#[derive(Debug, Clone)]
pub struct UmbrellaWorktree {
    root: PathBuf,
}

impl UmbrellaWorktree {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn lane_path(&self, repo_id: &str, lane_id: &str) -> Option<PathBuf> {
        let repo = canonical_path(repo_id)?;
        let lane = canonical_path(lane_id)?;
        if repo.contains('/') || lane.contains('/') {
            return None;
        }
        Some(self.root.join(repo).join(lane))
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::*;

    #[test]
    fn unreadable_identity_of_a_present_pid_is_unknown_not_exited() {
        assert_eq!(
            ProcfsHost::classify(None, "procfs:1", false),
            Liveness::Unknown
        );
        assert_eq!(
            ProcfsHost::classify(None, "procfs:1", true),
            Liveness::Exited
        );
        assert_eq!(
            ProcfsHost::classify(Some("procfs:2".into()), "procfs:1", false),
            Liveness::Reused
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_pid_with_a_malformed_identity_is_never_reported_exited() {
        let pid = std::process::id();
        let found = ProcfsHost::start_identity(pid).expect("own identity");
        assert_eq!(ProcfsHost.inspect(pid, &found), Liveness::Alive);
        assert!(!ProcfsHost::pid_absent(pid));
        assert_eq!(
            ProcfsHost::classify(None, &found, ProcfsHost::pid_absent(pid)),
            Liveness::Unknown
        );
    }

    /// Own pid's identity rewritten with another boot id or without one.
    #[cfg(target_os = "linux")]
    fn own_identity_variants() -> (u32, String, String, String) {
        let pid = std::process::id();
        let found = ProcfsHost::start_identity(pid).expect("own identity");
        let ticks = found
            .rsplit_once(':')
            .expect("boot-bound identity")
            .1
            .to_owned();
        let other_boot =
            format!("{PROCFS_IDENTITY_PREFIX}00000000-0000-0000-0000-000000000000:{ticks}");
        let legacy = format!("{PROCFS_IDENTITY_PREFIX}{ticks}");
        (pid, found, other_boot, legacy)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn identity_is_bound_to_the_boot_it_was_captured_on() {
        let (pid, found, other_boot, legacy) = own_identity_variants();
        assert_eq!(
            ProcfsHost::recorded_boot(&found),
            ProcfsHost::boot_id().as_deref()
        );
        assert_eq!(
            ProcfsHost.inspect(pid, &found),
            Liveness::Alive,
            "same boot, same start"
        );
        assert_eq!(
            ProcfsHost.inspect(pid, &other_boot),
            Liveness::Exited,
            "a process recorded on another boot cannot exist now, even if pid and ticks match"
        );
        assert_eq!(
            ProcfsHost.inspect(pid, &legacy),
            Liveness::Unknown,
            "a tick-only identity proves nothing"
        );
        let other_ticks = format!("{}:0", found.rsplit_once(':').unwrap().0);
        assert_eq!(ProcfsHost.inspect(pid, &other_ticks), Liveness::Reused);
    }
}
