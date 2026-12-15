//! The `verify:<attempt_id>` outbox consumer: snapshot worktree, mutation proof, manifest spool, recovery.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use akort_proto::v1;
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tonic::Status;

use super::{
    DiffBudget, DiffCounts, DiffSink, LEASE_REQUIRED, MANIFEST_MEDIA_TYPE, ManifestRecord,
    RawEntry, Settlement, VERIFY_KIND, VerifyAbort, VerifyCommand, VerifyConfig, attempt_of, git,
    intent_key, lane_policy, manifest_path, require_verify_lease, settle,
};
use crate::daemon::AkortDaemon;
use crate::error::{Rejection, issue, issue_status};
use crate::plan_engine::canonical_path;
use crate::state::FailedEntry;
use crate::storage::Tx;

type EntryStatus = v1::VerificationEntryStatus;

/// Wakes the worker after a decide enqueues; the claim runs on the writer, so it always sees the commit.
static WAKE: Notify = Notify::const_new();
/// Attempts this process is executing; recovery never touches their claims, spools or snapshots.
static IN_FLIGHT: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Fallback tick: storage only signals agent outbox kinds, and the wake permit is process-wide.
const IDLE_TICK: Duration = Duration::from_secs(5);
const ORPHAN_AGE_HOURS: i64 = 24;
const MAX_FAILED_ENTRIES: usize = 20;

pub const SNAPSHOT_MUTATED: &str = "SNAPSHOT_MUTATED";
pub const SNAPSHOT_UNAVAILABLE: &str = "SNAPSHOT_UNAVAILABLE";
pub const DIFF_UNAVAILABLE: &str = "DIFF_UNAVAILABLE";
pub const DIFF_MEMORY_LIMIT_EXCEEDED: &str = "DIFF_MEMORY_LIMIT_EXCEEDED";
pub const REPO_UNBOUND: &str = "REPO_UNBOUND";
pub const FAILED_ENTRIES: &str = "FAILED_ENTRIES";
pub const BUDGET_EXCEEDED: &str = "BUDGET_EXCEEDED";

pub(super) fn wake() {
    WAKE.notify_one();
}

fn in_flight() -> std::sync::MutexGuard<'static, BTreeSet<String>> {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Removes an attempt from `IN_FLIGHT` when its executor stops, including on a simulated crash.
struct FlightGuard(String);

impl Drop for FlightGuard {
    fn drop(&mut self) {
        in_flight().remove(&self.0);
    }
}

/// The FileLock grant an attempt's raw paths (both sides of R/C) must stay inside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathScope {
    /// No grant check; only for direct `run_attempt` callers such as tests.
    Unrestricted,
    /// Canonical repo-relative paths granted to the lane at the attempt's `scope_grant_version`.
    Granted(BTreeSet<String>),
}

impl PathScope {
    fn allows(&self, path: &str) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::Granted(paths) => canonical_path(path).is_some_and(|path| paths.contains(&path)),
        }
    }
}

/// Everything one attempt needs, independent of the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptSpec {
    /// UUID; names the snapshot, spool and recovery pointer.
    pub attempt_id: String,
    /// Bound repo root; `None` settles `REPO_UNBOUND`.
    pub repo: Option<PathBuf>,
    /// Baseline revision (any rev resolving to a commit).
    pub base: String,
    /// Attested head revision (any rev resolving to a commit).
    pub head: String,
    pub scope: PathScope,
    pub commands: Vec<VerifyCommand>,
    pub budget: Option<DiffBudget>,
}

/// One attempt's result; its manifest is durable before this is returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptOutcome {
    pub attempt_id: String,
    pub passed: bool,
    pub reason: Option<String>,
    /// The first `MAX_FAILED_ENTRIES` non-passing entries, in stream order.
    pub failed_entries: Vec<FailedEntry>,
    pub failed_entries_total: u64,
    pub manifest: ManifestRecord,
}

/// Where `run_one` stops; `ManifestDurable` simulates a crash between the manifest fsync and the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAt {
    Settled,
    ManifestDurable,
}

/// Drains `verify:*` intents until daemon shutdown; one attempt at a time (verify lease capacity 1).
pub(crate) async fn run(daemon: Arc<AkortDaemon>, config: VerifyConfig) {
    let Some(config) = config.resolved(daemon.state_dir()) else {
        tracing::warn!("verify worker disabled: no state dir and no verify roots configured");
        return;
    };
    let mut shutdown = daemon.shutdown_tx.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        let woken = WAKE.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        match run_one(&daemon, &config, StopAt::Settled).await {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(status) => {
                if *shutdown.borrow() {
                    break;
                }
                tracing::warn!(%status, "verify attempt failed; the claim is left for recovery");
            }
        }
        tokio::select! {
            biased;
            _ = shutdown.changed() => {}
            _ = &mut woken => {}
            _ = tokio::time::sleep(IDLE_TICK) => {}
        }
    }
}

/// Claims the oldest pending `verify:*` intent, runs it off the async runtime, then settles it under the writer.
pub async fn run_one(
    daemon: &AkortDaemon,
    config: &VerifyConfig,
    stop: StopAt,
) -> Result<Option<AttemptOutcome>, Status> {
    let config = config
        .resolved(daemon.state_dir())
        .ok_or_else(|| Status::failed_precondition("verify roots unresolved"))?;
    let Some(claim) = daemon.host(claim_next).await?.map_err(issue_status)? else {
        return Ok(None);
    };
    let _flight = FlightGuard(claim.spec.attempt_id.clone());
    let (spec, attempt_config, lease_blocked) =
        (claim.spec.clone(), config.clone(), claim.lease_blocked);
    let outcome = tokio::task::spawn_blocking(move || {
        if lease_blocked {
            persist_attempt(&spec, &attempt_config, |_, _| {
                Ok(Verdict::failed(LEASE_REQUIRED))
            })
        } else {
            run_attempt(&spec, &attempt_config)
        }
    })
    .await
    .map_err(|error| Status::internal(format!("verify task failed: {error}")))?
    .map_err(|error| Status::internal(format!("verify manifest write failed: {error}")))?;
    if stop == StopAt::Settled {
        settle_outcome(
            daemon,
            &config,
            &claim.lane_id,
            claim.claim_generation,
            &outcome,
        )
        .await?;
    }
    Ok(Some(outcome))
}

struct Claim {
    lane_id: String,
    claim_generation: u64,
    spec: AttemptSpec,
    /// Set when the node's `exclusive_resource` has no VERIFY lease; the attempt fails without running.
    lease_blocked: bool,
}

/// Writer-side claim: supersedes intents whose attempt is no longer current, then claims one.
fn claim_next(tx: &mut Tx) -> Result<Option<Claim>, Rejection> {
    loop {
        let row: Option<(String, String)> = tx
            .sql
            .query_row(
                "SELECT intent_key, target_id FROM outbox WHERE kind = ?1 AND state = 'pending'
                 ORDER BY created_cursor LIMIT 1",
                params![VERIFY_KIND],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let Some((key, lane_id)) = row else {
            return Ok(None);
        };
        let attestation = attempt_of(&key).and_then(|attempt_id| {
            tx.internal_ref()
                .nodes
                .get(&lane_id)
                .and_then(|meta| meta.attestation.clone())
                .filter(|a| a.attempt_id == attempt_id && a.passed.is_none())
        });
        let Some(attestation) =
            attestation.filter(|a| uuid::Uuid::parse_str(&a.attempt_id).is_ok())
        else {
            tx.sql
                .execute(
                    "UPDATE outbox SET state = 'done' WHERE intent_key = ?1",
                    params![key],
                )
                .map_err(sql_error)?;
            continue;
        };
        tx.sql
            .execute(
                "UPDATE outbox SET state = 'claimed', claim_generation = claim_generation + 1 WHERE intent_key = ?1",
                params![key],
            )
            .map_err(sql_error)?;
        let claim_generation: i64 = tx
            .sql
            .query_row(
                "SELECT claim_generation FROM outbox WHERE intent_key = ?1",
                params![key],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let policy = lane_policy(tx.state(), &lane_id);
        let scope = PathScope::Granted(
            tx.rows::<v1::FileLock>()
                .values()
                .filter(|lock| {
                    lock.holder_lane_id == lane_id
                        && lock.repo_id == attestation.repo_id
                        && lock.ownership_version <= attestation.scope_grant_version
                })
                .filter_map(|lock| canonical_path(&lock.canonical_path))
                .collect(),
        );
        let spec = AttemptSpec {
            attempt_id: attestation.attempt_id.clone(),
            repo: repo_root(tx, &lane_id)?,
            base: attestation.baseline_id.clone(),
            head: attestation.head_sha.clone(),
            scope,
            commands: policy.commands,
            budget: policy.budget,
        };
        let lease_blocked = tx
            .get::<v1::PlanNode>(&lane_id)
            .is_some_and(|node| require_verify_lease(tx.state(), tx.env, node).is_err());
        in_flight().insert(spec.attempt_id.clone());
        return Ok(Some(Claim {
            lane_id,
            claim_generation: claim_generation as u64,
            spec,
            lease_blocked,
        }));
    }
}

/// `NodeMeta.mission_id → Mission.project_id → project_repo_bindings.repo_root`.
fn repo_root(tx: &Tx, lane_id: &str) -> Result<Option<PathBuf>, Rejection> {
    let Some(project_id) = tx
        .internal_ref()
        .nodes
        .get(lane_id)
        .and_then(|meta| tx.get::<v1::Mission>(&meta.mission_id))
        .map(|mission| mission.project_id.clone())
        .filter(|project_id| !project_id.is_empty())
    else {
        return Ok(None);
    };
    let root: Option<String> = tx
        .sql
        .query_row(
            "SELECT repo_root FROM project_repo_bindings WHERE project_id = ?1",
            params![project_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    Ok(root.map(PathBuf::from))
}

fn sql_error(_: rusqlite::Error) -> Rejection {
    issue(v1::IssueCode::Unsupported)
}

/// Settles under the writer; a stale or rejected settlement discards the claim instead.
async fn settle_outcome(
    daemon: &AkortDaemon,
    config: &VerifyConfig,
    lane_id: &str,
    claim_generation: u64,
    outcome: &AttemptOutcome,
) -> Result<(), Status> {
    let (lane, attempt) = (lane_id.to_owned(), outcome.attempt_id.clone());
    let (passed, manifest) = (outcome.passed, outcome.manifest.clone());
    let (failed_entries, failed_entries_total) =
        (outcome.failed_entries.clone(), outcome.failed_entries_total);
    let settled = daemon
        .host(move |tx| {
            let settlement = Settlement {
                claim_generation,
                manifest,
                failed_entries,
                failed_entries_total,
            };
            settle(tx, &lane, &attempt, passed, Some(&settlement))
        })
        .await?;
    if let Err(rejection) = settled {
        tracing::info!(attempt_id = %outcome.attempt_id, issue = ?rejection.code(), "verify attempt discarded");
        let key = intent_key(&outcome.attempt_id);
        daemon
            .host(move |tx| {
                tx.sql
                    .execute(
                        "UPDATE outbox SET state = 'done' WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                        params![key, claim_generation as i64],
                    )
                    .map_err(sql_error)
            })
            .await?
            .map_err(issue_status)?;
    }
    if let Ok(path) = pointer_path(config, &outcome.attempt_id) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

/// Runs one attempt to a fsynced manifest and recovery pointer without touching the database; `Err` is manifest I/O only.
pub fn run_attempt(spec: &AttemptSpec, config: &VerifyConfig) -> io::Result<AttemptOutcome> {
    persist_attempt(spec, config, |snapshot_root, spool| {
        evaluate(spec, config, snapshot_root, spool)
    })
}

/// Spools the header, lets `verdict` stream entries, then makes the manifest and recovery pointer durable.
fn persist_attempt(
    spec: &AttemptSpec,
    config: &VerifyConfig,
    verdict: impl FnOnce(&Path, &mut Spool) -> io::Result<Verdict>,
) -> io::Result<AttemptOutcome> {
    if uuid::Uuid::parse_str(&spec.attempt_id).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "attempt_id must be a UUID",
        ));
    }
    let (snapshot_root, manifest_root) = roots(config)?;
    let mut spool = Spool::create(manifest_root, &spec.attempt_id)?;
    spool.line(&json!({"attempt_id": spec.attempt_id, "base": spec.base, "head": spec.head}))?;
    let verdict = verdict(snapshot_root, &mut spool)?;
    spool.line(&json!({"passed": verdict.passed(), "reason": verdict.reason}))?;
    spool.line(&verdict.counts)?;
    let manifest = spool.persist(manifest_root, verdict.counts)?;
    let outcome = AttemptOutcome {
        attempt_id: spec.attempt_id.clone(),
        passed: verdict.passed(),
        reason: verdict.reason,
        failed_entries: verdict.failed_entries,
        failed_entries_total: verdict.failed_entries_total,
        manifest,
    };
    write_durable(
        &pointer_path(config, &spec.attempt_id)?,
        &serde_json::to_vec(&outcome)?,
    )?;
    Ok(outcome)
}

fn roots(config: &VerifyConfig) -> io::Result<(&Path, &Path)> {
    match (&config.snapshot_root, &config.manifest_root) {
        (Some(snapshot), Some(manifest)) => Ok((snapshot, manifest)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "verify roots unresolved",
        )),
    }
}

#[derive(Default)]
struct Verdict {
    reason: Option<String>,
    counts: DiffCounts,
    failed_entries: Vec<FailedEntry>,
    failed_entries_total: u64,
}

impl Verdict {
    fn failed(reason: impl Into<String>) -> Self {
        Self {
            reason: Some(reason.into()),
            ..Self::default()
        }
    }

    fn passed(&self) -> bool {
        self.reason.is_none()
    }

    fn fail(&mut self, reason: impl Into<String>) {
        self.reason.get_or_insert_with(|| reason.into());
    }
}

fn evaluate(
    spec: &AttemptSpec,
    config: &VerifyConfig,
    snapshot_root: &Path,
    spool: &mut Spool,
) -> io::Result<Verdict> {
    let Some(repo) = spec.repo.as_deref() else {
        return Ok(Verdict::failed(REPO_UNBOUND));
    };
    let (Some(base), Some(head)) = (
        resolve_commit(repo, &spec.base),
        resolve_commit(repo, &spec.head),
    ) else {
        return Ok(Verdict::failed(DIFF_UNAVAILABLE));
    };
    let entries_start = spool.position()?;
    let mut sink = ManifestSink {
        spool,
        scope: &spec.scope,
        failed: Vec::new(),
        failed_total: 0,
        io_error: None,
    };
    let diff = git::diff_entries(repo, &base, &head, config, &mut sink);
    let (failed_entries, failed_entries_total, io_error) = (
        std::mem::take(&mut sink.failed),
        sink.failed_total,
        sink.io_error.take(),
    );
    if let Some(error) = io_error {
        return Err(error);
    }
    let mut verdict = match diff {
        Ok(counts) => Verdict {
            reason: (failed_entries_total > 0).then(|| FAILED_ENTRIES.to_owned()),
            counts,
            failed_entries,
            failed_entries_total,
        },
        Err(abort) => {
            spool.rewind(entries_start)?;
            return Ok(Verdict::failed(abort_reason(&abort)));
        }
    };
    if spec
        .budget
        .is_some_and(|budget| budget.exceeded_by(&verdict.counts))
    {
        verdict.fail(BUDGET_EXCEEDED);
    }
    let snapshot = Snapshot {
        repo,
        dir: snapshot_root.join(&spec.attempt_id),
    };
    if snapshot.add(&head).is_err() {
        verdict.fail(SNAPSHOT_UNAVAILABLE);
        return Ok(verdict);
    }
    if !snapshot.pristine(&head) {
        verdict.reason = Some(SNAPSHOT_MUTATED.to_owned());
        return Ok(verdict);
    }
    let target_dir = cargo_target_dir(snapshot_root);
    for (index, command) in spec.commands.iter().enumerate() {
        if !run_command(command, &snapshot.dir, &target_dir) {
            verdict.fail(format!("COMMAND_FAILED:{index}"));
            break;
        }
    }
    if !snapshot.pristine(&head) {
        verdict.reason = Some(SNAPSHOT_MUTATED.to_owned());
    }
    Ok(verdict)
}

fn abort_reason(abort: &VerifyAbort) -> String {
    match abort {
        VerifyAbort::Status(EntryStatus::DiffMemoryLimitExceeded) => {
            DIFF_MEMORY_LIMIT_EXCEEDED.to_owned()
        }
        VerifyAbort::Status(_) => DIFF_UNAVAILABLE.to_owned(),
        VerifyAbort::OutOfScope(path) => format!("OUT_OF_SCOPE:{path}"),
    }
}

/// Shared across attempts so builds stay warm, and outside every snapshot so commands never dirty one.
fn cargo_target_dir(snapshot_root: &Path) -> PathBuf {
    let parent = snapshot_root.parent().unwrap_or(snapshot_root);
    parent.join("target")
}

fn run_command(command: &VerifyCommand, dir: &Path, target_dir: &Path) -> bool {
    let Some((program, args)) = command.argv.split_first() else {
        return false;
    };
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .envs(command.env.iter().map(|(key, value)| (key, value)))
        .env("CARGO_TARGET_DIR", target_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

struct ManifestSink<'a> {
    spool: &'a mut Spool,
    scope: &'a PathScope,
    failed: Vec<FailedEntry>,
    failed_total: u64,
    io_error: Option<io::Error>,
}

impl DiffSink for ManifestSink<'_> {
    fn on_raw_entry(&mut self, entry: &RawEntry) -> Result<(), VerifyAbort> {
        for path in [&entry.src_path, &entry.dst_path] {
            if !path.is_empty() && !self.scope.allows(path) {
                return Err(VerifyAbort::OutOfScope(path.clone()));
            }
        }
        Ok(())
    }

    fn on_added(&mut self, _path: &str, _bytes: &[u8]) {}

    fn on_entry(&mut self, entry: v1::VerificationEntry) -> Result<(), VerifyAbort> {
        let status = entry.status();
        if !matches!(status, EntryStatus::Passed | EntryStatus::MetadataChanged) {
            self.failed_total += 1;
            if self.failed.len() < MAX_FAILED_ENTRIES {
                self.failed.push(FailedEntry {
                    path: entry.path.clone(),
                    change_kind: entry.change_kind.clone(),
                    old_mode: entry.old_mode.clone(),
                    new_mode: entry.new_mode.clone(),
                    status: status as i32,
                    reason: entry.reason.clone(),
                });
            }
        }
        let line = json!({
            "path": entry.path,
            "old_mode": entry.old_mode,
            "new_mode": entry.new_mode,
            "change_kind": entry.change_kind,
            "status": status.as_str_name(),
            "reason": entry.reason,
        });
        self.spool.line(&line).map_err(|error| {
            self.io_error = Some(error);
            VerifyAbort::Status(EntryStatus::DiffUnavailable)
        })
    }
}

/// Append-only manifest spool, ~200 B per entry on disk and a fixed buffer in RAM.
struct Spool {
    path: PathBuf,
    out: BufWriter<File>,
}

impl Spool {
    fn create(manifest_root: &Path, attempt_id: &str) -> io::Result<Self> {
        let dir = manifest_root.join("spool");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{attempt_id}.jsonl"));
        Ok(Self {
            out: BufWriter::new(File::create(&path)?),
            path,
        })
    }

    fn line<T: Serialize>(&mut self, value: &T) -> io::Result<()> {
        serde_json::to_writer(&mut self.out, value)?;
        self.out.write_all(b"\n")
    }

    fn position(&mut self) -> io::Result<u64> {
        self.out.flush()?;
        self.out.get_mut().stream_position()
    }

    fn rewind(&mut self, position: u64) -> io::Result<()> {
        self.out.flush()?;
        let file = self.out.get_mut();
        file.set_len(position)?;
        file.seek(SeekFrom::Start(position)).map(drop)
    }

    /// fsync → hash → rename to `<manifest_root>/sha256/<hex>` → fsync the directory.
    fn persist(self, manifest_root: &Path, counts: DiffCounts) -> io::Result<ManifestRecord> {
        let file = self.out.into_inner().map_err(|error| error.into_error())?;
        file.sync_all()?;
        drop(file);
        let (digest, size_bytes) = digest_file(&self.path)?;
        let dir = manifest_root.join("sha256");
        fs::create_dir_all(&dir)?;
        let hex = digest.trim_start_matches("sha256:");
        fs::rename(&self.path, dir.join(hex))?;
        File::open(&dir)?.sync_all()?;
        Ok(ManifestRecord {
            digest,
            size_bytes,
            counts,
        })
    }
}

fn digest_file(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((format!("sha256:{}", hex::encode(hasher.finalize())), size))
}

fn pointer_path(config: &VerifyConfig, attempt_id: &str) -> io::Result<PathBuf> {
    let (_, manifest_root) = roots(config)?;
    Ok(manifest_root
        .join("attempts")
        .join(format!("{attempt_id}.json")))
}

/// temp → fsync → rename → fsync the directory.
fn write_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "pointer has no parent"))?;
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    File::open(dir)?.sync_all()
}

/// A durable outcome whose manifest still hashes to its digest; anything else is re-run.
fn read_pointer(config: &VerifyConfig, attempt_id: &str) -> Option<AttemptOutcome> {
    let bytes = fs::read(pointer_path(config, attempt_id).ok()?).ok()?;
    let outcome: AttemptOutcome = serde_json::from_slice(&bytes).ok()?;
    let path = manifest_path(config, &outcome.manifest.digest).ok()?;
    let intact = outcome.attempt_id == attempt_id
        && digest_file(&path).ok()?
            == (outcome.manifest.digest.clone(), outcome.manifest.size_bytes)
        && super::read_manifest_counts(config, &outcome.manifest.digest).ok()?
            == outcome.manifest.counts;
    intact.then_some(outcome)
}

/// The git CLI with system/global config, hooks and inherited repository variables neutralised.
fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.quotePath=false",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(var);
    }
    command
}

fn git_ok(dir: &Path, args: &[&std::ffi::OsStr]) -> bool {
    git_command(dir)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn resolve_commit(repo: &Path, rev: &str) -> Option<String> {
    let output = git_command(repo)
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
        .arg(format!("{rev}^{{commit}}"))
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let sha = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    let hex =
        matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (output.status.success() && hex).then_some(sha)
}

/// A detached worktree at the attested head; removed (and pruned) on drop, whatever happened.
struct Snapshot<'a> {
    repo: &'a Path,
    dir: PathBuf,
}

impl Snapshot<'_> {
    fn add(&self, head: &str) -> io::Result<()> {
        if let Some(parent) = self.dir.parent() {
            fs::create_dir_all(parent)?;
        }
        let added = git_ok(
            self.repo,
            &[
                "worktree".as_ref(),
                "add".as_ref(),
                "--detach".as_ref(),
                self.dir.as_os_str(),
                head.as_ref(),
            ],
        );
        if added {
            Ok(())
        } else {
            Err(io::Error::other("git worktree add failed"))
        }
    }

    /// `rev-parse HEAD == head` and an empty `status --porcelain=v2 -z --untracked-files=all`.
    fn pristine(&self, head: &str) -> bool {
        resolve_commit(&self.dir, "HEAD").as_deref() == Some(head) && status_is_clean(&self.dir)
    }
}

impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        let _ = git_ok(
            self.repo,
            &[
                "worktree".as_ref(),
                "remove".as_ref(),
                "--force".as_ref(),
                self.dir.as_os_str(),
            ],
        );
        let _ = git_ok(self.repo, &["worktree".as_ref(), "prune".as_ref()]);
        if self.dir.exists() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Reads at most one byte of status output, so a heavily mutated tree costs nothing to reject.
fn status_is_clean(dir: &Path) -> bool {
    let Ok(mut child) = git_command(dir)
        .args(["status", "--porcelain=v2", "-z", "--untracked-files=all"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let mut first = [0u8; 1];
    let empty = child
        .stdout
        .take()
        .is_some_and(|mut stdout| matches!(stdout.read(&mut first), Ok(0)));
    if !empty {
        let _ = child.kill();
    }
    child.wait().is_ok_and(|status| status.success()) && empty
}

/// Re-attaches durable outcomes of unsettled claims, re-queues the rest, then removes orphaned files.
pub(crate) async fn recover(
    daemon: &AkortDaemon,
    config: &VerifyConfig,
    now: DateTime<Utc>,
) -> Result<(), Status> {
    let Some(config) = config.resolved(daemon.state_dir()) else {
        return Ok(());
    };
    let stranded = daemon.host(stranded_claims).await?.map_err(issue_status)?;
    for (key, lane_id, claim_generation) in stranded {
        let attempt_id = attempt_of(&key).unwrap_or_default().to_owned();
        let durable = {
            let (config, attempt_id) = (config.clone(), attempt_id.clone());
            tokio::task::spawn_blocking(move || read_pointer(&config, &attempt_id))
                .await
                .map_err(|error| Status::internal(format!("verify recovery failed: {error}")))?
        };
        match durable {
            Some(outcome) => {
                settle_outcome(daemon, &config, &lane_id, claim_generation, &outcome).await?;
            }
            None => {
                daemon
                    .host(move |tx| {
                        tx.sql
                            .execute(
                                "UPDATE outbox SET state = 'pending' WHERE intent_key = ?1 AND state = 'claimed' AND claim_generation = ?2",
                                params![key, claim_generation as i64],
                            )
                            .map_err(sql_error)
                    })
                    .await?
                    .map_err(issue_status)?;
                wake();
            }
        }
    }
    let referenced: BTreeSet<String> = daemon.read(|state| {
        state
            .rows::<v1::Artifact>()
            .values()
            .filter(|artifact| artifact.media_type == MANIFEST_MEDIA_TYPE)
            .map(|artifact| artifact.digest.clone())
            .collect()
    });
    let repos: Vec<String> = daemon
        .store
        .read_sql(|sql| {
            let mut statement = sql.prepare("SELECT repo_root FROM project_repo_bindings")?;
            let roots = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(roots)
        })
        .await?;
    tokio::task::spawn_blocking(move || sweep_files(&config, &referenced, &repos, now))
        .await
        .map_err(|error| Status::internal(format!("verify sweep failed: {error}")))?;
    Ok(())
}

/// Claimed `verify:*` intents no executor in this process owns: the previous process died holding them.
fn stranded_claims(tx: &mut Tx) -> Result<Vec<(String, String, u64)>, Rejection> {
    let mut statement = tx
        .sql
        .prepare("SELECT intent_key, target_id, claim_generation FROM outbox WHERE kind = ?1 AND state = 'claimed'")
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![VERIFY_KIND], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? as u64,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let flying = in_flight();
    Ok(rows
        .into_iter()
        .filter(|(key, _, _)| attempt_of(key).is_some_and(|attempt| !flying.contains(attempt)))
        .collect())
}

/// Spools and snapshots of attempts not in flight go now; manifests and pointers after 24 h unreferenced.
fn sweep_files(
    config: &VerifyConfig,
    referenced: &BTreeSet<String>,
    repos: &[String],
    now: DateTime<Utc>,
) {
    let Ok((snapshot_root, manifest_root)) = roots(config) else {
        return;
    };
    let cutoff = now - chrono::TimeDelta::hours(ORPHAN_AGE_HOURS);
    let flying = in_flight().clone();
    let idle = |path: &Path| {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        !flying.contains(stem)
    };
    let older = |path: &Path| {
        fs::symlink_metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| DateTime::<Utc>::from(modified) < cutoff)
    };
    for path in dir_entries(&manifest_root.join("spool")) {
        if idle(&path) {
            let _ = fs::remove_file(&path);
        }
    }
    for path in dir_entries(snapshot_root) {
        if idle(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
    for path in dir_entries(&manifest_root.join("attempts")) {
        if idle(&path) && older(&path) {
            let _ = fs::remove_file(&path);
        }
    }
    for path in dir_entries(&manifest_root.join("sha256")) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !referenced.contains(&format!("sha256:{name}")) && older(&path) {
            let _ = fs::remove_file(&path);
        }
    }
    for repo in repos {
        let _ = git_ok(Path::new(repo), &["worktree".as_ref(), "prune".as_ref()]);
    }
}

fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{Actor, DaemonConfig};
    use crate::plan_engine::verify::{
        plan_verify_lane, read_manifest_counts, settle_attempt, sweep_orphans,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("akort-verify-{label}-{}", uuid::Uuid::now_v7()));
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sh_git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }

    fn commit_all(repo: &Path, message: &str) -> String {
        sh_git(repo, &["add", "-A"]);
        sh_git(repo, &["commit", "-q", "-m", message]);
        sh_git(repo, &["rev-parse", "HEAD"])
    }

    /// base: `a.txt` (6 lines); head: renamed to `b.txt` with one line edited.
    fn rename_repo(root: &Path) -> (PathBuf, String, String) {
        let repo = root.join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        sh_git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "one\ntwo\nthree\nfour\nfive\nsix\n").expect("write");
        let base = commit_all(&repo, "base");
        fs::remove_file(repo.join("a.txt")).expect("rm");
        fs::write(repo.join("b.txt"), "one\ntwo\nTHREE\nfour\nfive\nsix\n").expect("write");
        let head = commit_all(&repo, "head");
        (repo, base, head)
    }

    fn config(root: &Path) -> VerifyConfig {
        VerifyConfig {
            snapshot_root: Some(root.join("verify/wt")),
            manifest_root: Some(root.join("verify/manifests")),
            ..VerifyConfig::default()
        }
    }

    fn spec(repo: &Path, base: &str, head: &str) -> AttemptSpec {
        AttemptSpec {
            attempt_id: uuid::Uuid::now_v7().to_string(),
            repo: Some(repo.to_owned()),
            base: base.to_owned(),
            head: head.to_owned(),
            scope: PathScope::Unrestricted,
            commands: Vec::new(),
            budget: None,
        }
    }

    fn shell(script: &str) -> VerifyCommand {
        VerifyCommand {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            env: Vec::new(),
        }
    }

    fn manifest_lines(config: &VerifyConfig, outcome: &AttemptOutcome) -> Vec<serde_json::Value> {
        let path = manifest_path(config, &outcome.manifest.digest).expect("path");
        fs::read_to_string(path)
            .expect("manifest")
            .lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect()
    }

    #[test]
    fn rename_with_one_line_edit_passes_and_persists_a_durable_manifest() {
        let root = TempDir::new("rename");
        let (repo, base, head) = rename_repo(&root.0);
        let config = config(&root.0);
        let spec = spec(&repo, &base, &head);
        let outcome = run_attempt(&spec, &config).expect("attempt");
        assert!(outcome.passed, "{outcome:?}");
        let counts = DiffCounts {
            files: 1,
            added: 1,
            removed: 1,
        };
        assert_eq!(outcome.manifest.counts, counts);
        assert_eq!(
            read_manifest_counts(&config, &outcome.manifest.digest).expect("counts"),
            counts
        );
        let lines = manifest_lines(&config, &outcome);
        assert_eq!(lines.len(), 4, "header, one entry, outcome, counts");
        assert_eq!(lines[1]["change_kind"], "R");
        assert_eq!(lines[1]["path"], "b.txt");
        assert_eq!(read_pointer(&config, &spec.attempt_id), Some(outcome));
        assert!(
            !root.0.join("verify/wt").join(&spec.attempt_id).exists(),
            "snapshot removed"
        );
        assert!(
            dir_entries(&root.0.join("verify/manifests/spool")).is_empty(),
            "spool renamed away"
        );
        assert!(
            sh_git(&repo, &["worktree", "list", "--porcelain"])
                .lines()
                .filter(|l| l.starts_with("worktree "))
                .count()
                == 1
        );
    }

    #[test]
    fn grant_check_covers_both_rename_paths_and_discards_entries() {
        let root = TempDir::new("scope");
        let (repo, base, head) = rename_repo(&root.0);
        let config = config(&root.0);
        let only_dst = AttemptSpec {
            scope: PathScope::Granted(BTreeSet::from(["b.txt".to_owned()])),
            ..spec(&repo, &base, &head)
        };
        let outcome = run_attempt(&only_dst, &config).expect("attempt");
        assert!(!outcome.passed);
        assert_eq!(outcome.reason.as_deref(), Some("OUT_OF_SCOPE:a.txt"));
        assert_eq!(outcome.manifest.counts, DiffCounts::default());
        assert_eq!(
            manifest_lines(&config, &outcome).len(),
            3,
            "no entries survive an abort"
        );
        let both = AttemptSpec {
            scope: PathScope::Granted(BTreeSet::from(["a.txt".to_owned(), "b.txt".to_owned()])),
            ..spec(&repo, &base, &head)
        };
        assert!(run_attempt(&both, &config).expect("attempt").passed);
    }

    #[test]
    fn commands_run_in_the_snapshot_and_mutations_fail_the_attempt() {
        let root = TempDir::new("mutate");
        let (repo, base, head) = rename_repo(&root.0);
        let config = config(&root.0);
        let outside_target = AttemptSpec {
            commands: vec![shell(
                r#"test -f b.txt && test -n "$CARGO_TARGET_DIR" && case "$CARGO_TARGET_DIR" in "$PWD"*) exit 1;; esac"#,
            )],
            ..spec(&repo, &base, &head)
        };
        let clean = run_attempt(&outside_target, &config).expect("attempt");
        assert!(clean.passed, "{clean:?}");
        for script in [
            "echo x >> b.txt",
            "touch untracked.txt",
            "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m x",
        ] {
            let mutating = AttemptSpec {
                commands: vec![shell(script)],
                ..spec(&repo, &base, &head)
            };
            let outcome = run_attempt(&mutating, &config).expect("attempt");
            assert_eq!(
                outcome.reason.as_deref(),
                Some(SNAPSHOT_MUTATED),
                "{script}"
            );
            assert!(!outcome.passed);
        }
        assert_eq!(
            sh_git(&repo, &["status", "--porcelain"]),
            "",
            "the bound repo is never touched"
        );
        let failing = AttemptSpec {
            commands: vec![shell("exit 3")],
            ..spec(&repo, &base, &head)
        };
        assert_eq!(
            run_attempt(&failing, &config)
                .expect("attempt")
                .reason
                .as_deref(),
            Some("COMMAND_FAILED:0")
        );
    }

    #[test]
    fn failed_entries_keep_the_first_twenty_and_count_all() {
        let root = TempDir::new("failed");
        let repo = root.0.join("repo");
        fs::create_dir_all(&repo).expect("repo");
        sh_git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("keep.txt"), "keep\n").expect("write");
        let base = commit_all(&repo, "base");
        for i in 0..25 {
            fs::write(
                repo.join(format!("c{i:02}.txt")),
                "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> x\n",
            )
            .expect("write");
        }
        let head = commit_all(&repo, "head");
        let config = config(&root.0);
        let outcome = run_attempt(&spec(&repo, &base, &head), &config).expect("attempt");
        assert_eq!(outcome.reason.as_deref(), Some(FAILED_ENTRIES));
        assert_eq!(outcome.failed_entries_total, 25);
        assert_eq!(outcome.failed_entries.len(), MAX_FAILED_ENTRIES);
        assert_eq!(outcome.failed_entries[0].path, "c00.txt");
        assert_eq!(outcome.failed_entries[0].status, EntryStatus::Failed as i32);
        assert_eq!(
            manifest_lines(&config, &outcome).len(),
            25 + 3,
            "every entry is spooled to disk"
        );
    }

    #[test]
    fn unbound_repo_and_budget_fail_closed() {
        let root = TempDir::new("closed");
        let (repo, base, head) = rename_repo(&root.0);
        let config = config(&root.0);
        let unbound = AttemptSpec {
            repo: None,
            ..spec(&repo, &base, &head)
        };
        assert_eq!(
            run_attempt(&unbound, &config)
                .expect("attempt")
                .reason
                .as_deref(),
            Some(REPO_UNBOUND)
        );
        let bloated = AttemptSpec {
            budget: Some(DiffBudget {
                max_files: 1,
                max_added: 0,
            }),
            ..spec(&repo, &base, &head)
        };
        assert_eq!(
            run_attempt(&bloated, &config)
                .expect("attempt")
                .reason
                .as_deref(),
            Some(BUDGET_EXCEEDED)
        );
        let unknown = spec(&repo, &base, "no-such-rev");
        assert_eq!(
            run_attempt(&unknown, &config)
                .expect("attempt")
                .reason
                .as_deref(),
            Some(DIFF_UNAVAILABLE)
        );
    }

    const LANE: &str = "lane-verify";
    const REPO_ID: &str = "repo-verify";

    /// A daemon with mission → project → repo binding, the lane, and FileLocks on both rename paths.
    async fn verify_daemon(
        root: &Path,
        repo: &Path,
        exclusive_resource: Option<&str>,
    ) -> Arc<AkortDaemon> {
        let daemon = AkortDaemon::open(DaemonConfig::new(root.join("state"))).expect("open daemon");
        let (repo, resource) = (
            repo.display().to_string(),
            exclusive_resource.map(str::to_owned),
        );
        daemon
            .host(move |tx| {
                tx.put(v1::Mission {
                    r#ref: Some(tx.make_ref("missions", "mission-verify", 1)),
                    project_id: "project-verify".into(),
                    ..Default::default()
                });
                tx.sql
                    .execute(
                        "INSERT INTO project_repo_bindings (project_id, repo_root, updated_at) VALUES ('project-verify', ?1, 'now')",
                        params![repo],
                    )
                    .map_err(sql_error)?;
                crate::plan_engine::add_node(
                    tx,
                    "mission-verify",
                    REPO_ID,
                    v1::PlanNode {
                        id: LANE.into(),
                        kind: Some(v1::PlanNodeKind::Lane as i32),
                        exclusive_resource: resource,
                        ..Default::default()
                    },
                )?;
                for path in ["a.txt", "b.txt"] {
                    tx.put(v1::FileLock {
                        r#ref: Some(tx.make_ref("file_locks", &format!("{REPO_ID}:{path}"), 1)),
                        repo_id: REPO_ID.into(),
                        canonical_path: path.into(),
                        holder_lane_id: LANE.into(),
                        ..Default::default()
                    });
                }
                Ok(())
            })
            .await
            .expect("host")
            .expect("seed");
        daemon
    }

    fn verify_request(daemon: &AkortDaemon, base: &str, head: &str) -> v1::PlanVerifyLaneRequest {
        v1::PlanVerifyLaneRequest {
            meta: Some(v1::CommandMeta {
                client_request_id: uuid::Uuid::now_v7().to_string(),
                target: Some(v1::Target {
                    environment_id: daemon.environment_id().to_owned(),
                    node_id: Some(LANE.into()),
                    ..Default::default()
                }),
                expected_revision: 0,
                device_id: Actor::owner().device,
            }),
            baseline_ref: Some(v1::Ref {
                kind: "baselines".into(),
                id: base.into(),
                ..Default::default()
            }),
            head_sha: head.into(),
        }
    }

    async fn verify(daemon: &AkortDaemon, base: &str, head: &str) -> String {
        let receipt = daemon
            .submit(&Actor::owner(), verify_request(daemon, base, head))
            .await
            .expect("submit");
        assert!(receipt.issue.is_none(), "{receipt:?}");
        receipt.result.expect("attestation ref").id
    }

    fn attestation(daemon: &AkortDaemon) -> crate::state::Attestation {
        daemon.read(|state| {
            state.internal.nodes[LANE]
                .attestation
                .clone()
                .expect("attestation")
        })
    }

    fn evidence_revision(daemon: &AkortDaemon) -> u64 {
        daemon.read(|state| {
            state
                .get::<v1::PlanNode>(LANE)
                .expect("node")
                .evidence_revision
        })
    }

    async fn outbox_state(daemon: &AkortDaemon, attempt_id: &str) -> String {
        let key = intent_key(attempt_id);
        daemon
            .store
            .read_sql(move |sql| {
                Ok(sql.query_row(
                    "SELECT state FROM outbox WHERE intent_key = ?1",
                    params![key],
                    |row| row.get(0),
                )?)
            })
            .await
            .expect("outbox row")
    }

    #[tokio::test]
    async fn attempts_bind_the_tuple_and_settle_strictly_by_attempt_id() {
        let root = TempDir::new("tuple");
        let (repo, base, head) = rename_repo(&root.0);
        let daemon = verify_daemon(&root.0, &repo, None).await;
        let first = verify(&daemon, &base, &head).await;
        let bound = attestation(&daemon);
        assert_eq!(bound.attempt_id, first);
        assert_eq!(
            (
                bound.head_sha.as_str(),
                bound.baseline_id.as_str(),
                bound.repo_id.as_str()
            ),
            (head.as_str(), base.as_str(), REPO_ID)
        );
        assert_eq!(bound.policy_hash, super::super::policy_hash(None));
        assert_eq!(bound.commands_hash, super::super::commands_hash(&[]));
        assert_eq!(
            (bound.evidence_revision, evidence_revision(&daemon)),
            (1, 1)
        );

        let retry = verify(&daemon, &base, &head).await;
        assert_ne!(retry, first, "a same-SHA retry mints a new attempt");
        assert_eq!(
            evidence_revision(&daemon),
            1,
            "same head, grant and policy keep evidence_revision"
        );
        assert_eq!(
            outbox_state(&daemon, &first).await,
            "done",
            "the superseded intent is retired"
        );
        let (lane, stale) = (LANE.to_owned(), first.clone());
        let rejected = daemon
            .host(move |tx| settle_attempt(tx, &lane, &stale, true))
            .await
            .expect("host");
        assert_eq!(
            rejected.expect_err("stale").code(),
            Some(v1::IssueCode::StaleTurn)
        );
        let unknown = daemon
            .host(|tx| settle_attempt(tx, LANE, "unknown", true))
            .await
            .expect("host");
        assert_eq!(
            unknown.expect_err("unknown").code(),
            Some(v1::IssueCode::StaleTurn)
        );

        let config = config(&root.0);
        let outcome = run_one(&daemon, &config, StopAt::Settled)
            .await
            .expect("run")
            .expect("claimed");
        assert_eq!(outcome.attempt_id, retry);
        let settled = attestation(&daemon);
        assert_eq!(settled.passed, Some(true));
        assert_eq!(
            settled.diffstat,
            Some(DiffCounts {
                files: 1,
                added: 1,
                removed: 1
            })
        );
        assert_eq!(
            (settled.failed_entries.len(), settled.failed_entries_total),
            (0, 0)
        );
        assert_eq!(settled.artifact_ref.as_deref(), Some(retry.as_str()));
        let artifact = daemon
            .read(|state| state.get::<v1::Artifact>(&retry).cloned())
            .expect("artifact");
        assert_eq!(
            (artifact.digest, artifact.media_type.as_str()),
            (outcome.manifest.digest, MANIFEST_MEDIA_TYPE)
        );
        assert_eq!(outbox_state(&daemon, &retry).await, "done");
        assert!(
            run_one(&daemon, &config, StopAt::Settled)
                .await
                .expect("idle")
                .is_none()
        );

        let (_, _, next_head) = {
            fs::write(repo.join("b.txt"), "one\ntwo\nTHREE\nfour\nfive\nSIX\n").expect("write");
            (0, 0, commit_all(&repo, "next"))
        };
        verify(&daemon, &base, &next_head).await;
        assert_eq!(
            evidence_revision(&daemon),
            2,
            "a head change bumps evidence_revision"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn crash_after_manifest_fsync_is_reattached_by_recovery() {
        let root = TempDir::new("crash");
        let (repo, base, head) = rename_repo(&root.0);
        let daemon = verify_daemon(&root.0, &repo, None).await;
        let config = config(&root.0);
        let attempt = verify(&daemon, &base, &head).await;
        let outcome = run_one(&daemon, &config, StopAt::ManifestDurable)
            .await
            .expect("run")
            .expect("claimed");
        assert_eq!(outbox_state(&daemon, &attempt).await, "claimed");
        assert_eq!(
            attestation(&daemon).passed,
            None,
            "nothing committed before the crash"
        );

        sweep_orphans(&daemon, &config, daemon.now())
            .await
            .expect("sweep");
        let settled = attestation(&daemon);
        assert_eq!(settled.passed, Some(true));
        assert_eq!(settled.diffstat, Some(outcome.manifest.counts));
        assert_eq!(outbox_state(&daemon, &attempt).await, "done");
        assert!(
            read_pointer(&config, &attempt).is_none(),
            "pointer consumed"
        );
        assert!(
            manifest_path(&config, &outcome.manifest.digest)
                .expect("path")
                .exists(),
            "referenced manifest kept"
        );

        let later = daemon.now() + chrono::TimeDelta::hours(25);
        sweep_orphans(&daemon, &config, later).await.expect("sweep");
        assert!(
            manifest_path(&config, &outcome.manifest.digest)
                .expect("path")
                .exists(),
            "referenced manifest survives 24 h"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    async fn crash_before_the_manifest_requeues_and_sweeps_leftovers() {
        let root = TempDir::new("requeue");
        let (repo, base, head) = rename_repo(&root.0);
        let daemon = verify_daemon(&root.0, &repo, None).await;
        let config = config(&root.0);
        let attempt = verify(&daemon, &base, &head).await;
        let claim = daemon
            .host(claim_next)
            .await
            .expect("host")
            .expect("claim")
            .expect("pending");
        assert_eq!(
            claim.spec.scope,
            PathScope::Granted(BTreeSet::from(["a.txt".to_owned(), "b.txt".to_owned()]))
        );
        assert_eq!(claim.spec.repo.as_deref(), Some(repo.as_path()));
        in_flight().remove(&attempt);
        let leftover = root.0.join("verify/wt").join(&attempt);
        fs::create_dir_all(&leftover).expect("leftover snapshot");
        let spool = root.0.join("verify/manifests/spool");
        fs::create_dir_all(&spool).expect("spool dir");
        fs::write(spool.join(format!("{attempt}.jsonl")), "{}\n").expect("partial spool");
        let orphan = root.0.join("verify/manifests/sha256").join("0".repeat(64));
        fs::create_dir_all(orphan.parent().expect("parent")).expect("sha dir");
        fs::write(&orphan, "{}\n").expect("orphan manifest");

        sweep_orphans(&daemon, &config, daemon.now())
            .await
            .expect("sweep");
        assert_eq!(
            outbox_state(&daemon, &attempt).await,
            "pending",
            "no durable result: re-queued"
        );
        assert!(!leftover.exists() && dir_entries(&spool).is_empty());
        assert!(
            orphan.exists(),
            "unreferenced manifests wait out the 24 h grace"
        );
        sweep_orphans(
            &daemon,
            &config,
            daemon.now() + chrono::TimeDelta::hours(25),
        )
        .await
        .expect("sweep");
        assert!(!orphan.exists());

        let outcome = run_one(&daemon, &config, StopAt::Settled)
            .await
            .expect("run")
            .expect("re-claimed");
        assert!(outcome.passed);
        assert_eq!(
            attestation(&daemon).claim_generation,
            2,
            "the re-run holds a newer claim"
        );
        daemon.shutdown();
    }

    #[tokio::test]
    #[ignore = "needs Track A require_phase_lease"]
    async fn exclusive_resource_without_a_verify_lease_is_gate_blocked() {
        let root = TempDir::new("lease");
        let (repo, base, head) = rename_repo(&root.0);
        let daemon = verify_daemon(&root.0, &repo, Some("gpu")).await;
        let request = verify_request(&daemon, &base, &head);
        let decided = daemon
            .host(move |tx| plan_verify_lane(tx, &request).map(drop))
            .await
            .expect("host");
        assert_eq!(
            decided.expect_err("lease required").code(),
            Some(v1::IssueCode::GateBlocked)
        );
        daemon.shutdown();
    }
}
