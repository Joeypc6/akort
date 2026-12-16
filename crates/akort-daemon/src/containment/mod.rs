pub mod egress;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use command_fds::{CommandFdExt, FdMapping};
use tokio::process::{Child, Command};
use zeroize::Zeroizing;

use crate::daemon::{AkortDaemon, SESSION_TOKEN_FILE, UNIX_SOCKET_FILE};

pub const DEFAULT_BWRAP_BINARY: &str = "/usr/bin/bwrap";
pub const ENV_AGENT_ID: &str = "AKORT_AGENT_ID";
pub const ENV_WORKTREE: &str = "AKORT_WORKTREE";
pub const ENV_MCP_SOCK: &str = "AKORT_MCP_SOCK";
pub const ENV_EGRESS_SOCK: &str = "AKORT_EGRESS_SOCK";
pub const ENV_AGENT_TOKEN: &str = "AKORT_AGENT_TOKEN";

/// Loopback port the in-sandbox egress forwarder listens on; the netns is private so it is constant.
pub const EGRESS_FORWARDER_PORT: u16 = 3128;
// Child-local fd numbers: every other daemon fd is swept, these are remapped in `pre_exec`.
const TOKEN_CHILD_FD: i32 = 3;
const STATUS_CHILD_FD: i32 = 4;
const FORWARDER_READY_READ_CHILD_FD: i32 = 5;
const FORWARDER_READY_WRITE_CHILD_FD: i32 = 6;
const SECCOMP_CHILD_FD: i32 = 7;
const SCOPE_JOIN_CHILD_FD: i32 = 8;
const RESERVED_CHILD_FDS: [u32; 6] = [3, 4, 5, 6, 7, 8];
const LAUNCH_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

const DEFAULT_ENV_ALLOWLIST: &[&str] = &["PATH", "LANG", "LC_ALL", "TERM", "TZ"];
const AGENT_HOME_ROOT: &str = "agent-home";
const FORBIDDEN_HOST_FILES: &[&str] = &[SESSION_TOKEN_FILE, UNIX_SOCKET_FILE, "akortd.sqlite3"];

#[derive(Debug, thiserror::Error)]
pub enum ContainmentError {
    #[error("OS worker containment unavailable: {reason}")]
    ContainmentUnavailable { reason: String },
    #[error("invalid worker sandbox spec: {0}")]
    InvalidSpec(String),
    #[error("worker launch refused: {reason}")]
    LaunchRefused { reason: String },
    /// The launcher exited before acknowledging its cgroup join: nothing past it ever ran.
    #[error("lease scope join refused: {reason}")]
    JoinRefused { reason: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("daemon: {0}")]
    Daemon(#[from] crate::DaemonError),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NetworkMode {
    #[default]
    Offline,
    EgressProxy {
        egress_sock_path: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainmentMode {
    Contained,
    UncontainedOverride,
}

#[derive(Debug, Clone)]
pub struct ContainmentProbe {
    pub bwrap_binary: PathBuf,
    pub seccomp_enabled: bool,
    pub disable_userns: bool,
}

#[derive(Debug, Clone)]
pub struct ContainmentPolicy {
    pub allow_uncontained_local_workers: bool,
    pub bwrap_binary: PathBuf,
    pub enable_seccomp: bool,
    pub disable_userns: bool,
    pub extra_ro_paths: Vec<PathBuf>,
}

impl Default for ContainmentPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainmentPolicy {
    pub fn new() -> Self {
        Self {
            allow_uncontained_local_workers: false,
            bwrap_binary: PathBuf::from(DEFAULT_BWRAP_BINARY),
            enable_seccomp: true,
            disable_userns: true,
            extra_ro_paths: Vec::new(),
        }
    }

    pub fn from_daemon(daemon: &AkortDaemon) -> Self {
        Self::new().with_allow_uncontained_local_workers(daemon.allow_uncontained_local_workers())
    }

    pub fn with_allow_uncontained_local_workers(mut self, allow: bool) -> Self {
        self.allow_uncontained_local_workers = allow;
        self
    }

    pub fn with_bwrap_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.bwrap_binary = path.into();
        self
    }

    pub fn with_seccomp(mut self, enable: bool) -> Self {
        self.enable_seccomp = enable;
        self
    }

    pub fn with_disable_userns(mut self, disable: bool) -> Self {
        self.disable_userns = disable;
        self
    }

    pub fn with_extra_ro_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.extra_ro_paths.push(path.into());
        self
    }
}

#[derive(Debug, Clone)]
pub struct WorkerSandboxSpec {
    pub agent_id: String,
    pub worktree_path: PathBuf,
    pub allowed_ro_paths: Vec<PathBuf>,
    pub rw_paths: Vec<PathBuf>,
    /// Bound writable at the same path, before the read-only binds, so a read-only path nested inside stays read-only.
    pub allowed_rw_paths: Vec<PathBuf>,
    pub agent_socket_dir: PathBuf,
    pub mcp_sock_path: Option<PathBuf>,
    pub agent_bearer_token: Option<Zeroizing<String>>,
    /// Sealed memfd from [`seal_agent_token`]; stays CLOEXEC in the daemon and is reopened per launch.
    pub agent_token_fd: Option<Arc<OwnedFd>>,
    /// `akort-mcp-bridge` binary run inside the sandbox as the loopback egress forwarder.
    pub egress_forwarder: Option<PathBuf>,
    pub allow_uncontained_local_workers: bool,
    pub network_mode: NetworkMode,
    pub max_rss_bytes: Option<u64>,
    pub env_allowlist: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    pub allow_inherited_fds: Vec<u32>,
    pub scope_join: Option<ScopeJoin>,
    /// Argv run in front of the spawned program (S7 `__lane-shim`); the prefix execs the rest.
    pub launcher_prefix: Vec<OsString>,
}

/// What became of a launch's lease scope join; unset means the launch never attempted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinOutcome {
    /// The launcher acknowledged its `cgroup.procs` write before exec: the whole tree is inside the scope.
    Joined,
    /// The launcher provably exited before acknowledging; nothing past it ran.
    Refused,
    /// No acknowledgement within the deadline; the launcher may have joined.
    Unconfirmed,
}

/// A scope's open `cgroup.procs` handed to a trusted launcher that joins before bubblewrap forks, and the outcome
/// the launch records for its caller. One per launch attempt.
#[derive(Clone)]
pub struct ScopeJoin {
    procs: Arc<OwnedFd>,
    outcome: Arc<OnceLock<JoinOutcome>>,
}

impl ScopeJoin {
    pub fn new(procs: OwnedFd) -> Self {
        Self {
            procs: Arc::new(procs),
            outcome: Arc::default(),
        }
    }

    pub fn outcome(&self) -> Option<JoinOutcome> {
        self.outcome.get().copied()
    }

    fn settle(&self, outcome: JoinOutcome) {
        let _ = self.outcome.set(outcome);
    }
}

impl PartialEq for ScopeJoin {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.outcome, &other.outcome)
    }
}

impl Eq for ScopeJoin {}

impl std::fmt::Debug for ScopeJoin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopeJoin")
            .field("outcome", &self.outcome())
            .finish_non_exhaustive()
    }
}

impl WorkerSandboxSpec {
    pub fn new(
        agent_id: impl Into<String>,
        worktree_path: impl Into<PathBuf>,
        agent_socket_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            worktree_path: worktree_path.into(),
            allowed_ro_paths: Vec::new(),
            rw_paths: Vec::new(),
            allowed_rw_paths: Vec::new(),
            agent_socket_dir: agent_socket_dir.into(),
            mcp_sock_path: None,
            agent_bearer_token: None,
            agent_token_fd: None,
            egress_forwarder: None,
            allow_uncontained_local_workers: false,
            network_mode: NetworkMode::Offline,
            max_rss_bytes: None,
            env_allowlist: DEFAULT_ENV_ALLOWLIST
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
            extra_env: BTreeMap::new(),
            allow_inherited_fds: Vec::new(),
            scope_join: None,
            launcher_prefix: Vec::new(),
        }
    }

    pub fn with_allowed_ro_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.allowed_ro_paths.push(path.into());
        self
    }

    /// Same-path rw bind; must lie inside [`agent_home_dir`] with no symlink components.
    pub fn with_rw_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.rw_paths.push(path.into());
        self
    }

    pub fn with_allowed_rw_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.allowed_rw_paths.push(path.into());
        self
    }

    pub fn with_mcp_sock_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.mcp_sock_path = Some(path.into());
        self
    }

    pub fn with_agent_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.agent_bearer_token = Some(Zeroizing::new(token.into()));
        self
    }

    pub fn with_agent_token_fd(mut self, fd: OwnedFd) -> Self {
        self.agent_token_fd = Some(Arc::new(fd));
        self
    }

    /// Requires `NetworkMode::EgressProxy`; exports `HTTPS_PROXY`/`HTTP_PROXY` once the forwarder is ready.
    pub fn with_egress_forwarder(mut self, bridge_binary: impl Into<PathBuf>) -> Self {
        self.egress_forwarder = Some(bridge_binary.into());
        self
    }

    pub fn with_allow_uncontained_local_workers(mut self, allow: bool) -> Self {
        self.allow_uncontained_local_workers = allow;
        self
    }

    pub fn with_network_mode(mut self, mode: NetworkMode) -> Self {
        self.network_mode = mode;
        self
    }

    pub fn with_max_rss_bytes(mut self, bytes: u64) -> Self {
        self.max_rss_bytes = Some(bytes);
        self
    }

    pub fn with_env_allowlist(mut self, keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.env_allowlist = keys.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_extra_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_env.insert(key.into(), value.into());
        self
    }

    pub fn with_allow_inherited_fd(mut self, fd: u32) -> Self {
        self.allow_inherited_fds.push(fd);
        self
    }

    pub fn with_scope_join(mut self, join: Option<ScopeJoin>) -> Self {
        self.scope_join = join;
        self
    }

    pub fn with_launcher_prefix(
        mut self,
        prefix: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        self.launcher_prefix = prefix.into_iter().map(Into::into).collect();
        self
    }
}

pub struct SpawnIo {
    pub stdin: Stdio,
    pub stdout: Stdio,
    pub stderr: Stdio,
}

impl Default for SpawnIo {
    fn default() -> Self {
        Self::piped()
    }
}

impl SpawnIo {
    pub fn piped() -> Self {
        Self {
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
        }
    }

    pub fn inherit() -> Self {
        Self {
            stdin: Stdio::inherit(),
            stdout: Stdio::inherit(),
            stderr: Stdio::inherit(),
        }
    }
}

pub struct ContainedChild {
    pub child: Child,
    pub mode: ContainmentMode,
}

impl ContainedChild {
    /// SIGKILLs the launch's whole process group; the child leads it (`process_group(0)`).
    pub fn kill_process_group(&self) {
        if let Some(pid) = self.child.id() {
            kill_process_group(pid);
        }
    }
}

fn kill_process_group(pid: u32) {
    if let Some(pgid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
    }
}

/// Seals a bearer into a CLOEXEC memfd (offset 0) for [`WorkerSandboxSpec::with_agent_token_fd`].
#[cfg(target_os = "linux")]
pub fn seal_agent_token(token: &str) -> Result<OwnedFd, ContainmentError> {
    use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
    use std::io::{Seek, SeekFrom, Write};
    if token.is_empty() || token.contains(['\n', '\r', '\0']) {
        return Err(ContainmentError::InvalidSpec(
            "agent token must be non-empty and single-line".into(),
        ));
    }
    let fd = memfd_create(
        "akort-agent-token",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(std::io::Error::from)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    file.seek(SeekFrom::Start(0))?;
    let fd = OwnedFd::from(file);
    fcntl_add_seals(
        &fd,
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )
    .map_err(std::io::Error::from)?;
    Ok(fd)
}

#[cfg(not(target_os = "linux"))]
pub fn seal_agent_token(_token: &str) -> Result<OwnedFd, ContainmentError> {
    Err(ContainmentError::ContainmentUnavailable {
        reason: "sealed token fds require Linux memfd".into(),
    })
}

/// A fresh read-only open file description at offset 0, so repeated launches never share a read offset.
#[cfg(target_os = "linux")]
fn reopen_token_fd(fd: &OwnedFd) -> Result<OwnedFd, ContainmentError> {
    use std::os::fd::AsRawFd;
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| ContainmentError::Io(error.into()))
}

#[cfg(target_os = "linux")]
fn launch_token_fd(spec: &WorkerSandboxSpec) -> Result<Option<OwnedFd>, ContainmentError> {
    match (&spec.agent_bearer_token, &spec.agent_token_fd) {
        (Some(_), Some(_)) => Err(ContainmentError::InvalidSpec(
            "agent_bearer_token and agent_token_fd are mutually exclusive".into(),
        )),
        (Some(token), None) => seal_agent_token(token).map(Some),
        (None, Some(fd)) => reopen_token_fd(fd).map(Some),
        (None, None) => Ok(None),
    }
}

/// Bearer for the explicit uncontained override, delivered through the direct child env.
fn uncontained_token(
    spec: &WorkerSandboxSpec,
) -> Result<Option<Zeroizing<String>>, ContainmentError> {
    match (&spec.agent_bearer_token, &spec.agent_token_fd) {
        (Some(_), Some(_)) => Err(ContainmentError::InvalidSpec(
            "agent_bearer_token and agent_token_fd are mutually exclusive".into(),
        )),
        (Some(token), None) => Ok(Some(token.clone())),
        (None, Some(fd)) => token_from_fd(fd).map(Some),
        (None, None) => Ok(None),
    }
}

#[cfg(target_os = "linux")]
fn token_from_fd(fd: &OwnedFd) -> Result<Zeroizing<String>, ContainmentError> {
    read_token_secret(reopen_token_fd(fd)?)
}

#[cfg(not(target_os = "linux"))]
fn token_from_fd(_fd: &OwnedFd) -> Result<Zeroizing<String>, ContainmentError> {
    Err(ContainmentError::ContainmentUnavailable {
        reason: "sealed token fds are Linux-only; pass agent_bearer_token for local-trust launches"
            .into(),
    })
}

#[cfg(target_os = "linux")]
fn read_token_secret(fd: OwnedFd) -> Result<Zeroizing<String>, ContainmentError> {
    use std::io::Read;
    let mut raw = Zeroizing::new(String::new());
    std::fs::File::from(fd).read_to_string(&mut raw)?;
    let token = raw.trim_end_matches('\n');
    if token.is_empty() {
        return Err(ContainmentError::LaunchRefused {
            reason: "agent token fd is empty".into(),
        });
    }
    Ok(Zeroizing::new(token.to_owned()))
}

pub fn agent_socket_dir(state_dir: &Path, agent_id: &str) -> Result<PathBuf, ContainmentError> {
    validate_agent_id(agent_id)?;
    Ok(state_dir.join("agent-sockets").join(agent_id))
}

pub fn ensure_agent_socket_dir(
    state_dir: &Path,
    agent_id: &str,
) -> Result<PathBuf, ContainmentError> {
    let sockets_root = state_dir.join("agent-sockets");
    let dir = agent_socket_dir(state_dir, agent_id)?;
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sockets_root, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

pub fn agent_home_dir(state_dir: &Path, agent_id: &str) -> Result<PathBuf, ContainmentError> {
    validate_agent_id(agent_id)?;
    Ok(state_dir.join(AGENT_HOME_ROOT).join(agent_id))
}

/// Creates `$STATE_DIR/agent-home/<agent_id>` (0700, no symlinks) and returns it for `with_rw_path`.
pub fn ensure_agent_home_dir(
    state_dir: &Path,
    agent_id: &str,
) -> Result<PathBuf, ContainmentError> {
    validate_agent_id(agent_id)?;
    let state_dir = std::fs::canonicalize(state_dir)?;
    let components = [OsStr::new(AGENT_HOME_ROOT), OsStr::new(agent_id)];
    open_private_dir_chain(&state_dir, &components, DirChainMode::CreatePrivate)?;
    agent_home_dir(&state_dir, agent_id)
}

fn validate_agent_id(agent_id: &str) -> Result<(), ContainmentError> {
    if agent_id.is_empty()
        || agent_id.contains(['/', '\\', '\0'])
        || agent_id == "."
        || agent_id == ".."
    {
        return Err(ContainmentError::InvalidSpec(format!(
            "invalid agent_id {agent_id:?}"
        )));
    }
    let mut components = Path::new(agent_id).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(ContainmentError::InvalidSpec(format!(
            "agent_id must be a single path component: {agent_id:?}"
        ))),
    }
}

fn rejects_host_secret_exposure(path: &Path, label: &str) -> Result<(), ContainmentError> {
    if path == Path::new("/")
        || path == Path::new("/etc")
        || path == Path::new("/etc/resolv.conf")
        || path == Path::new("/proc")
        || path.starts_with("/proc/")
        || path == Path::new("/dev")
    {
        return Err(ContainmentError::InvalidSpec(format!(
            "{label} may not expose {}",
            path.display()
        )));
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && FORBIDDEN_HOST_FILES.contains(&name)
    {
        return Err(ContainmentError::InvalidSpec(format!(
            "{label} may not expose host daemon file {name}"
        )));
    }
    if path.is_dir() {
        for forbidden in FORBIDDEN_HOST_FILES {
            if path.join(forbidden).exists() {
                return Err(ContainmentError::InvalidSpec(format!(
                    "{label} ({}) must not expose host state dir containing {forbidden}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn daemon_state_dir_of(
    agent_socket_dir: &Path,
    agent_id: &str,
) -> Result<PathBuf, ContainmentError> {
    let layout_error = || {
        ContainmentError::InvalidSpec(format!(
            "agent_socket_dir {} must be $STATE_DIR/agent-sockets/{agent_id}",
            agent_socket_dir.display()
        ))
    };
    if agent_socket_dir.file_name() != Some(OsStr::new(agent_id)) {
        return Err(layout_error());
    }
    let sockets_root = agent_socket_dir.parent().ok_or_else(layout_error)?;
    if sockets_root.file_name() != Some(OsStr::new("agent-sockets")) {
        return Err(layout_error());
    }
    sockets_root
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(layout_error)
}

fn reject_state_dir_overlap(
    mount_canon: &Path,
    state_dir_canon: &Path,
    label: &str,
) -> Result<(), ContainmentError> {
    if mount_canon.starts_with(state_dir_canon) || state_dir_canon.starts_with(mount_canon) {
        return Err(ContainmentError::InvalidSpec(format!(
            "{label} ({}) overlaps daemon state dir ({})",
            mount_canon.display(),
            state_dir_canon.display()
        )));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirChainMode {
    CreatePrivate,
    VerifyPrivate,
}

#[cfg(unix)]
fn open_private_dir_chain(
    base: &Path,
    components: &[&OsStr],
    mode: DirChainMode,
) -> Result<(), ContainmentError> {
    use rustix::fs::{CWD, Mode, OFlags, fchmod, fstat, mkdirat, openat};
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let daemon_uid = rustix::process::geteuid().as_raw();
    let mut current = base.to_path_buf();
    let mut fd = openat(CWD, base, dir_flags, Mode::empty()).map_err(std::io::Error::from)?;
    for component in components {
        current.push(component);
        let invalid = |reason: String| {
            ContainmentError::InvalidSpec(format!(
                "rw_path component {}: {reason}",
                current.display()
            ))
        };
        if mode == DirChainMode::CreatePrivate {
            match mkdirat(&fd, *component, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(std::io::Error::from(error).into()),
            }
        }
        // O_NOFOLLOW refuses a symlinked component before anything is created or chmodded under it.
        fd = openat(&fd, *component, dir_flags | OFlags::NOFOLLOW, Mode::empty()).map_err(
            |error| invalid(format!("must be a real directory, not a symlink ({error})")),
        )?;
        let stat = fstat(&fd).map_err(std::io::Error::from)?;
        if stat.st_uid != daemon_uid {
            return Err(invalid(format!(
                "owned by uid {}, not daemon uid {daemon_uid}",
                stat.st_uid
            )));
        }
        match mode {
            DirChainMode::CreatePrivate => {
                fchmod(&fd, Mode::from_raw_mode(0o700)).map_err(std::io::Error::from)?;
            }
            DirChainMode::VerifyPrivate if stat.st_mode & 0o022 != 0 => {
                return Err(invalid(format!(
                    "group/world writable (mode {:o})",
                    stat.st_mode & 0o7777
                )));
            }
            DirChainMode::VerifyPrivate => {}
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn open_private_dir_chain(
    base: &Path,
    _components: &[&OsStr],
    _mode: DirChainMode,
) -> Result<(), ContainmentError> {
    Err(ContainmentError::InvalidSpec(format!(
        "private dir under {} cannot be verified on this platform",
        base.display()
    )))
}

fn validate_rw_path(
    raw: &Path,
    state_dir: &Path,
    agent_id: &str,
) -> Result<PathBuf, ContainmentError> {
    let agent_home = agent_home_dir(state_dir, agent_id)?;
    let components: Vec<&OsStr> = match raw.strip_prefix(state_dir) {
        Ok(rest) if raw.starts_with(&agent_home) => rest
            .components()
            .map(|component| match component {
                Component::Normal(name) => Ok(name),
                _ => Err(()),
            })
            .collect::<Result<_, _>>()
            .map_err(|()| {
                ContainmentError::InvalidSpec(format!(
                    "rw_path {} must be a normalized path",
                    raw.display()
                ))
            })?,
        _ => {
            return Err(ContainmentError::InvalidSpec(format!(
                "rw_path {} must be inside {}",
                raw.display(),
                agent_home.display()
            )));
        }
    };
    open_private_dir_chain(state_dir, &components, DirChainMode::VerifyPrivate)?;
    Ok(raw.to_path_buf())
}

fn verify_agent_socket(
    child: &Path,
    dir_canon: &Path,
    label: &str,
) -> Result<PathBuf, ContainmentError> {
    let parent = child
        .parent()
        .ok_or_else(|| ContainmentError::InvalidSpec(format!("{label} has no parent directory")))?;
    let parent_canon = std::fs::canonicalize(parent).map_err(|error| {
        ContainmentError::InvalidSpec(format!(
            "{label} parent {} is not accessible: {error}",
            parent.display()
        ))
    })?;
    if parent_canon != dir_canon {
        return Err(ContainmentError::InvalidSpec(format!(
            "{label} ({}) must reside directly inside agent_socket_dir ({})",
            child.display(),
            dir_canon.display()
        )));
    }
    let file_name = child
        .file_name()
        .ok_or_else(|| ContainmentError::InvalidSpec(format!("{label} missing file name")))?;
    let socket = parent_canon.join(file_name);
    if !is_unix_socket(&socket) {
        return Err(ContainmentError::InvalidSpec(format!(
            "{label} ({}) must be an existing Unix socket, not a symlink or other file",
            socket.display()
        )));
    }
    Ok(socket)
}

#[cfg(unix)]
fn is_unix_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

#[cfg(not(unix))]
fn is_unix_socket(_path: &Path) -> bool {
    false
}

struct ValidatedPaths {
    worktree: PathBuf,
    ro_paths: Vec<PathBuf>,
    /// Shared writable dirs, bound before the read-only paths.
    allowed_rw_paths: Vec<PathBuf>,
    /// Agent-home writable dirs inside the state dir, bound after the worktree.
    rw_paths: Vec<PathBuf>,
    mcp_sock_path: Option<PathBuf>,
    egress_sock_path: Option<PathBuf>,
    forwarder_bridge: Option<PathBuf>,
    state_dir: PathBuf,
}

fn validate_spec(
    policy: &ContainmentPolicy,
    spec: &WorkerSandboxSpec,
) -> Result<ValidatedPaths, ContainmentError> {
    validate_agent_id(&spec.agent_id)?;
    let worktree = std::fs::canonicalize(&spec.worktree_path).map_err(|error| {
        ContainmentError::InvalidSpec(format!(
            "worktree_path {} is invalid: {error}",
            spec.worktree_path.display()
        ))
    })?;
    if !worktree.is_dir() {
        return Err(ContainmentError::InvalidSpec(format!(
            "worktree_path {} is not a directory",
            worktree.display()
        )));
    }
    rejects_host_secret_exposure(&worktree, "worktree_path")?;

    let agent_socket_dir = std::fs::canonicalize(&spec.agent_socket_dir).map_err(|error| {
        ContainmentError::InvalidSpec(format!(
            "agent_socket_dir {} is invalid: {error}",
            spec.agent_socket_dir.display()
        ))
    })?;
    if !agent_socket_dir.is_dir() {
        return Err(ContainmentError::InvalidSpec(format!(
            "agent_socket_dir {} is not a directory",
            agent_socket_dir.display()
        )));
    }
    let state_dir = daemon_state_dir_of(&agent_socket_dir, &spec.agent_id)?;

    let mcp_sock_path = match &spec.mcp_sock_path {
        Some(path) => Some(verify_agent_socket(
            path,
            &agent_socket_dir,
            "mcp_sock_path",
        )?),
        None => None,
    };
    let egress_sock_path = match &spec.network_mode {
        NetworkMode::Offline => None,
        NetworkMode::EgressProxy { egress_sock_path } => Some(verify_agent_socket(
            egress_sock_path,
            &agent_socket_dir,
            "egress_sock_path",
        )?),
    };

    if spec.extra_env.contains_key(ENV_AGENT_TOKEN) {
        return Err(ContainmentError::InvalidSpec(format!(
            "{ENV_AGENT_TOKEN} must be passed as a sealed token fd, not env"
        )));
    }
    if let Some(fd) = spec
        .allow_inherited_fds
        .iter()
        .find(|fd| RESERVED_CHILD_FDS.contains(fd))
    {
        return Err(ContainmentError::InvalidSpec(format!(
            "allow_inherited_fds may not use reserved fd {fd}"
        )));
    }
    let forwarder_bridge = match (&spec.egress_forwarder, &egress_sock_path) {
        (None, _) => None,
        (Some(_), None) => {
            return Err(ContainmentError::InvalidSpec(
                "egress_forwarder requires NetworkMode::EgressProxy".into(),
            ));
        }
        (Some(bridge), Some(_)) => {
            let canon = std::fs::canonicalize(bridge).map_err(|error| {
                ContainmentError::InvalidSpec(format!(
                    "egress_forwarder {} is invalid: {error}",
                    bridge.display()
                ))
            })?;
            if !canon.is_file() {
                return Err(ContainmentError::InvalidSpec(format!(
                    "egress_forwarder {} is not a file",
                    canon.display()
                )));
            }
            rejects_host_secret_exposure(&canon, "egress_forwarder")?;
            Some(canon)
        }
    };

    let ro_paths = canonical_mount_paths(
        policy
            .extra_ro_paths
            .iter()
            .chain(spec.allowed_ro_paths.iter()),
        "allowed_ro_paths",
    )?;
    let allowed_rw_paths = canonical_mount_paths(spec.allowed_rw_paths.iter(), "allowed_rw_paths")?;

    let mut rw_paths = Vec::new();
    for raw in &spec.rw_paths {
        let path = validate_rw_path(raw, &state_dir, &spec.agent_id)?;
        if !rw_paths.contains(&path) {
            rw_paths.push(path);
        }
    }

    Ok(ValidatedPaths {
        worktree,
        ro_paths,
        allowed_rw_paths,
        rw_paths,
        mcp_sock_path,
        egress_sock_path,
        forwarder_bridge,
        state_dir,
    })
}

fn canonical_mount_paths<'a>(
    raw_paths: impl Iterator<Item = &'a PathBuf>,
    label: &str,
) -> Result<Vec<PathBuf>, ContainmentError> {
    let mut paths = Vec::new();
    for raw in raw_paths {
        rejects_host_secret_exposure(raw, label)?;
        let canon = std::fs::canonicalize(raw).map_err(|error| {
            ContainmentError::InvalidSpec(format!(
                "{label} entry {} is invalid: {error}",
                raw.display()
            ))
        })?;
        rejects_host_secret_exposure(&canon, label)?;
        if !paths.contains(&canon) {
            paths.push(canon);
        }
    }
    Ok(paths)
}

fn collect_sandbox_env(
    spec: &WorkerSandboxSpec,
    paths: &ValidatedPaths,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in &spec.env_allowlist {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.clone(), value);
        }
    }
    env.entry("PATH".to_owned())
        .or_insert_with(|| "/usr/local/bin:/usr/bin:/bin".to_owned());
    env.entry("HOME".to_owned())
        .or_insert_with(|| "/tmp".to_owned());
    for (key, value) in &spec.extra_env {
        env.insert(key.clone(), value.clone());
    }
    env.insert(ENV_AGENT_ID.to_owned(), spec.agent_id.clone());
    env.insert(
        ENV_WORKTREE.to_owned(),
        paths.worktree.to_string_lossy().into_owned(),
    );
    if let Some(mcp_sock) = &paths.mcp_sock_path {
        env.insert(
            ENV_MCP_SOCK.to_owned(),
            mcp_sock.to_string_lossy().into_owned(),
        );
    }
    if let Some(egress_sock) = &paths.egress_sock_path {
        env.insert(
            ENV_EGRESS_SOCK.to_owned(),
            egress_sock.to_string_lossy().into_owned(),
        );
        env.entry("NO_PROXY".to_owned()).or_default();
    }
    // The bearer never enters this map: bwrap `--setenv` would put it in argv.
    env.remove(ENV_AGENT_TOKEN);
    env
}

#[cfg(target_os = "linux")]
struct TrampolinePlan<'a> {
    allow_inherited_fds: &'a [u32],
    max_rss_bytes: Option<u64>,
    token: bool,
    forwarder: Option<(&'a Path, &'a Path)>,
}

#[cfg(target_os = "linux")]
fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// Order matters: token read (fail closed) -> fd sweep -> forwarder ready -> ready byte -> exec.
#[cfg(target_os = "linux")]
fn build_fd_close_trampoline(plan: &TrampolinePlan<'_>) -> String {
    let mut keep = format!("0|1|2|{STATUS_CHILD_FD}");
    if plan.forwarder.is_some() {
        keep.push_str(&format!(
            "|{FORWARDER_READY_READ_CHILD_FD}|{FORWARDER_READY_WRITE_CHILD_FD}"
        ));
    }
    for fd in plan.allow_inherited_fds {
        if *fd >= 3 {
            keep.push('|');
            keep.push_str(&fd.to_string());
        }
    }
    let mut script = String::new();
    if plan.token {
        script.push_str(&format!(
            "IFS= read -r {ENV_AGENT_TOKEN} <&{TOKEN_CHILD_FD} && [ -n \"${ENV_AGENT_TOKEN}\" ] || exit 97; exec {TOKEN_CHILD_FD}<&-; "
        ));
    }
    script.push_str(&format!(
        "for f in /proc/self/fd/*; do fd=${{f##*/}}; case \"$fd\" in {keep}) ;; *[!0-9]*) ;; *) eval \"exec ${{fd}}<&-\" 2>/dev/null || true ;; esac; done;"
    ));
    if let Some(bytes) = plan.max_rss_bytes {
        let kib = bytes.div_ceil(1024).max(1);
        script.push_str(&format!(
            " prlimit --rss={bytes} --pid=$$ 2>/dev/null || ulimit -m {kib} 2>/dev/null || true;"
        ));
    }
    if let Some((bridge, sock)) = plan.forwarder {
        let port = EGRESS_FORWARDER_PORT;
        let (ready_read, ready_write) = (
            FORWARDER_READY_READ_CHILD_FD,
            FORWARDER_READY_WRITE_CHILD_FD,
        );
        let proxy = format!("http://127.0.0.1:{port}");
        // The forwarder sees neither the (still unexported) bearer nor any worker-allowlisted fd.
        let mut closed = format!("{STATUS_CHILD_FD}>&- {ready_read}>&-");
        for fd in plan.allow_inherited_fds.iter().filter(|fd| **fd >= 3) {
            closed.push_str(&format!(" {fd}>&-"));
        }
        script.push_str(&format!(
            " {bridge} egress 127.0.0.1:{port} {sock} --ready-fd {ready_write} >/dev/null {closed} & exec {ready_write}>&-; [ \"$(head -c 1 <&{ready_read})\" = R ] || exit 98; exec {ready_read}<&-; export HTTPS_PROXY={proxy} HTTP_PROXY={proxy} https_proxy={proxy} http_proxy={proxy};",
            bridge = sh_quote(bridge),
            sock = sh_quote(sock),
        ));
    }
    if plan.token {
        script.push_str(&format!(" export {ENV_AGENT_TOKEN};"));
    }
    script.push_str(&format!(
        " printf R >&{STATUS_CHILD_FD} || exit 99; exec {STATUS_CHILD_FD}>&-; exec \"$@\""
    ));
    script
}

#[cfg(target_os = "linux")]
fn push_bpf_insn(out: &mut Vec<u8>, code: u16, jt: u8, jf: u8, k: u32) {
    out.extend_from_slice(&code.to_ne_bytes());
    out.push(jt);
    out.push(jf);
    out.extend_from_slice(&k.to_ne_bytes());
}

#[cfg(target_os = "linux")]
struct SeccompArch {
    audit_arch: u32,
    ioctl: u32,
    ptrace: u32,
    process_vm_readv: u32,
    process_vm_writev: u32,
    io_uring_setup: u32,
    io_uring_enter: u32,
    io_uring_register: u32,
}

#[cfg(target_os = "linux")]
fn build_seccomp_bpf() -> Option<Vec<u8>> {
    const BPF_LD: u16 = 0x00;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JMP: u16 = 0x05;
    const BPF_JEQ: u16 = 0x10;
    const BPF_K: u16 = 0x00;
    const BPF_RET: u16 = 0x06;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const EPERM: u32 = 1;
    const TIOCSTI: u32 = 0x5412;

    #[cfg(target_arch = "x86_64")]
    const ARCH: Option<SeccompArch> = Some(SeccompArch {
        audit_arch: 0xC000_003E,
        ioctl: 16,
        ptrace: 101,
        process_vm_readv: 310,
        process_vm_writev: 311,
        io_uring_setup: 425,
        io_uring_enter: 426,
        io_uring_register: 427,
    });
    #[cfg(target_arch = "aarch64")]
    const ARCH: Option<SeccompArch> = Some(SeccompArch {
        audit_arch: 0xC000_00B7,
        ioctl: 29,
        ptrace: 117,
        process_vm_readv: 270,
        process_vm_writev: 271,
        io_uring_setup: 425,
        io_uring_enter: 426,
        io_uring_register: 427,
    });
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const ARCH: Option<SeccompArch> = None;

    let arch = ARCH?;

    #[cfg(target_endian = "little")]
    const ARG1_LOW_OFFSET: u32 = 24;
    #[cfg(target_endian = "big")]
    const ARG1_LOW_OFFSET: u32 = 28;

    let mut bpf = Vec::with_capacity(14 * 8);
    push_bpf_insn(&mut bpf, BPF_LD | BPF_W | BPF_ABS, 0, 0, 4);
    push_bpf_insn(&mut bpf, BPF_JMP | BPF_JEQ | BPF_K, 0, 11, arch.audit_arch);
    push_bpf_insn(&mut bpf, BPF_LD | BPF_W | BPF_ABS, 0, 0, 0);
    push_bpf_insn(&mut bpf, BPF_JMP | BPF_JEQ | BPF_K, 9, 0, arch.ptrace);
    push_bpf_insn(
        &mut bpf,
        BPF_JMP | BPF_JEQ | BPF_K,
        8,
        0,
        arch.process_vm_readv,
    );
    push_bpf_insn(
        &mut bpf,
        BPF_JMP | BPF_JEQ | BPF_K,
        7,
        0,
        arch.process_vm_writev,
    );
    push_bpf_insn(
        &mut bpf,
        BPF_JMP | BPF_JEQ | BPF_K,
        6,
        0,
        arch.io_uring_setup,
    );
    push_bpf_insn(
        &mut bpf,
        BPF_JMP | BPF_JEQ | BPF_K,
        5,
        0,
        arch.io_uring_enter,
    );
    push_bpf_insn(
        &mut bpf,
        BPF_JMP | BPF_JEQ | BPF_K,
        4,
        0,
        arch.io_uring_register,
    );
    push_bpf_insn(&mut bpf, BPF_JMP | BPF_JEQ | BPF_K, 0, 2, arch.ioctl);
    push_bpf_insn(&mut bpf, BPF_LD | BPF_W | BPF_ABS, 0, 0, ARG1_LOW_OFFSET);
    push_bpf_insn(&mut bpf, BPF_JMP | BPF_JEQ | BPF_K, 1, 0, TIOCSTI);
    push_bpf_insn(&mut bpf, BPF_RET | BPF_K, 0, 0, SECCOMP_RET_ALLOW);
    push_bpf_insn(&mut bpf, BPF_RET | BPF_K, 0, 0, SECCOMP_RET_ERRNO | EPERM);
    Some(bpf)
}

#[cfg(target_os = "linux")]
fn require_seccomp_program(program: Option<Vec<u8>>) -> Result<Vec<u8>, ContainmentError> {
    program.ok_or_else(|| ContainmentError::ContainmentUnavailable {
        reason: format!(
            "seccomp is required but no filter exists for target arch {}",
            std::env::consts::ARCH
        ),
    })
}

#[cfg(target_os = "linux")]
fn create_seccomp_memfd(
    policy: &ContainmentPolicy,
    inheritable: bool,
) -> Result<Option<std::fs::File>, ContainmentError> {
    use std::io::{Seek, SeekFrom, Write};
    if !policy.enable_seccomp {
        return Ok(None);
    }
    let program = require_seccomp_program(build_seccomp_bpf())?;
    let unavailable = |error: std::io::Error| ContainmentError::ContainmentUnavailable {
        reason: format!("failed to prepare seccomp memfd: {error}"),
    };
    // The probe passes the raw fd to bwrap; real launches remap a CLOEXEC copy in pre_exec.
    let flags = if inheritable {
        rustix::fs::MemfdFlags::empty()
    } else {
        rustix::fs::MemfdFlags::CLOEXEC
    };
    let fd = rustix::fs::memfd_create("akort-seccomp", flags)
        .map_err(|error| unavailable(error.into()))?;
    let mut file = std::fs::File::from(fd);
    file.write_all(&program).map_err(unavailable)?;
    file.seek(SeekFrom::Start(0)).map_err(unavailable)?;
    Ok(Some(file))
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mount {
    RoBind(PathBuf),
    Bind(PathBuf),
    Symlink { target: PathBuf, link: PathBuf },
}

#[cfg(target_os = "linux")]
fn host_path_or_symlink(path: &str) -> Option<Mount> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        Some(Mount::Symlink {
            target,
            link: path.into(),
        })
    } else {
        Some(Mount::RoBind(path.into()))
    }
}

#[cfg(target_os = "linux")]
fn os_ro_mounts() -> Vec<Mount> {
    let mut mounts = vec![Mount::RoBind("/usr".into())];
    mounts.extend(
        ["/bin", "/sbin", "/lib", "/lib64"]
            .into_iter()
            .filter_map(host_path_or_symlink),
    );
    // Mount only TLS/runtime config from /etc; deliberately omit /etc/resolv.conf.
    mounts.extend(
        [
            "/etc/ca-certificates",
            "/etc/ssl/certs",
            "/etc/ssl/openssl.cnf",
            "/etc/pki",
            "/etc/alternatives",
            "/etc/ld.so.cache",
            "/etc/ld.so.conf",
            "/etc/ld.so.conf.d",
            "/etc/localtime",
        ]
        .into_iter()
        .filter(|entry| Path::new(entry).exists())
        .map(|entry| Mount::RoBind(entry.into())),
    );
    mounts.extend(host_path_or_symlink("/etc/ssl/cert.pem"));
    mounts
}

#[cfg(target_os = "linux")]
fn worker_mounts(paths: &ValidatedPaths) -> Result<Vec<Mount>, ContainmentError> {
    let mut mounts = os_ro_mounts();
    mounts.extend(paths.allowed_rw_paths.iter().cloned().map(Mount::Bind));
    mounts.extend(paths.ro_paths.iter().cloned().map(Mount::RoBind));
    mounts.extend(paths.forwarder_bridge.iter().cloned().map(Mount::RoBind));
    mounts.push(Mount::Bind(paths.worktree.clone()));
    mounts.extend(paths.rw_paths.iter().cloned().map(Mount::Bind));
    let sockets: Vec<&PathBuf> = [&paths.mcp_sock_path, &paths.egress_sock_path]
        .into_iter()
        .flatten()
        .collect();
    mounts.extend(sockets.iter().map(|socket| Mount::Bind((*socket).clone())));
    let state_dir_grants: Vec<&PathBuf> = sockets
        .iter()
        .copied()
        .chain(paths.rw_paths.iter())
        .collect();
    validate_mounts(&mounts, &paths.state_dir, &state_dir_grants)?;
    Ok(mounts)
}

#[cfg(target_os = "linux")]
fn validate_mounts(
    mounts: &[Mount],
    state_dir: &Path,
    state_dir_grants: &[&PathBuf],
) -> Result<(), ContainmentError> {
    for mount in mounts {
        let (Mount::RoBind(source) | Mount::Bind(source)) = mount else {
            continue;
        };
        let canon = std::fs::canonicalize(source).map_err(|error| {
            ContainmentError::InvalidSpec(format!(
                "mount source {} is not accessible: {error}",
                source.display()
            ))
        })?;
        if state_dir_grants.iter().any(|granted| **granted == canon) {
            continue;
        }
        reject_state_dir_overlap(&canon, state_dir, "mount source")?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn append_mounts(args: &mut Vec<OsString>, mounts: &[Mount]) {
    for mount in mounts {
        let (flag, source, dest) = match mount {
            Mount::RoBind(path) => ("--ro-bind", path, path),
            Mount::Bind(path) => ("--bind", path, path),
            Mount::Symlink { target, link } => ("--symlink", target, link),
        };
        args.push(flag.into());
        args.push(source.as_os_str().to_owned());
        args.push(dest.as_os_str().to_owned());
    }
}

#[cfg(target_os = "linux")]
pub fn probe_containment_available(
    policy: &ContainmentPolicy,
) -> Result<ContainmentProbe, ContainmentError> {
    use std::os::fd::AsRawFd;

    if !policy.bwrap_binary.is_file() {
        return Err(ContainmentError::ContainmentUnavailable {
            reason: format!(
                "bwrap binary not found at {}",
                policy.bwrap_binary.display()
            ),
        });
    }
    let seccomp_file = create_seccomp_memfd(policy, true)?;

    let mut args: Vec<OsString> = vec![
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-net".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--clearenv".into(),
    ];
    if policy.disable_userns {
        args.push("--disable-userns".into());
    }
    append_mounts(&mut args, &os_ro_mounts());
    if let Some(file) = &seccomp_file {
        args.push("--seccomp".into());
        args.push(file.as_raw_fd().to_string().into());
    }
    args.push("--".into());
    args.push("/bin/sh".into());
    args.push("-c".into());
    args.push("true".into());

    let output = std::process::Command::new(&policy.bwrap_binary)
        .env_clear()
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| ContainmentError::ContainmentUnavailable {
            reason: format!(
                "failed to execute {}: {error}",
                policy.bwrap_binary.display()
            ),
        })?;
    drop(seccomp_file);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ContainmentError::ContainmentUnavailable {
            reason: format!("bwrap probe exited with {}: {stderr}", output.status),
        });
    }
    Ok(ContainmentProbe {
        bwrap_binary: policy.bwrap_binary.clone(),
        seccomp_enabled: policy.enable_seccomp,
        disable_userns: policy.disable_userns,
    })
}

#[cfg(not(target_os = "linux"))]
pub fn probe_containment_available(
    _policy: &ContainmentPolicy,
) -> Result<ContainmentProbe, ContainmentError> {
    Err(ContainmentError::ContainmentUnavailable {
        reason: "OS worker containment is currently only implemented for Linux bwrap".into(),
    })
}

/// Runs with a cleared environment before bubblewrap forks anything: joins the scope through the inherited
/// `cgroup.procs` fd, acknowledges with `J` on the status pipe, then execs bubblewrap; no `J`, no credited join.
#[cfg(target_os = "linux")]
fn scope_join_launcher() -> String {
    format!(
        "printf 0 >&{SCOPE_JOIN_CHILD_FD} || exit 96; exec {SCOPE_JOIN_CHILD_FD}>&-; printf J >&{STATUS_CHILD_FD} || exit 96; exec \"$@\""
    )
}

/// The launcher's `cgroup.procs` copy, refusing a [`ScopeJoin`] an earlier launch already used.
#[cfg(target_os = "linux")]
fn scope_join_fd(join: &ScopeJoin) -> Result<OwnedFd, ContainmentError> {
    if join.outcome().is_some() {
        return Err(ContainmentError::InvalidSpec(
            "a scope join is single-use".into(),
        ));
    }
    Ok(join.procs.try_clone()?)
}

/// Reads the status pipe: `J` first when `join` is set (EOF before it proves a refusal, silence is ambiguous),
/// then `R`.
#[cfg(target_os = "linux")]
fn await_launch_ready(
    status: std::io::PipeReader,
    timeout: std::time::Duration,
    join: Option<&ScopeJoin>,
) -> Result<(), ContainmentError> {
    use std::io::Read;
    let refused = |reason: String| ContainmentError::LaunchRefused { reason };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut status = status;
        loop {
            let mut byte = [0u8; 1];
            let read = status.read(&mut byte).map(|n| (n == 1).then_some(byte[0]));
            let done = !matches!(read, Ok(Some(_)));
            if tx.send(read).is_err() || done {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + timeout;
    let next = || rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
    if let Some(join) = join {
        let unconfirmed = |reason: String| {
            join.settle(JoinOutcome::Unconfirmed);
            refused(reason)
        };
        match next() {
            Ok(Ok(Some(b'J'))) => join.settle(JoinOutcome::Joined),
            Ok(Ok(None)) => {
                join.settle(JoinOutcome::Refused);
                return Err(ContainmentError::JoinRefused {
                    reason: "launcher exited before joining the lease scope".into(),
                });
            }
            Ok(Ok(Some(byte))) => {
                return Err(unconfirmed(format!("unexpected join byte {byte:#04x}")));
            }
            Ok(Err(error)) => return Err(unconfirmed(format!("join pipe failed: {error}"))),
            Err(_) => {
                return Err(unconfirmed(format!(
                    "scope join unacknowledged within {}ms",
                    timeout.as_millis()
                )));
            }
        }
    }
    match next() {
        Ok(Ok(Some(b'R'))) => Ok(()),
        Ok(Ok(None)) => Err(refused("worker exited before signalling readiness".into())),
        Ok(Ok(Some(byte))) => Err(refused(format!("unexpected readiness byte {byte:#04x}"))),
        Ok(Err(error)) => Err(refused(format!("readiness pipe failed: {error}"))),
        Err(_) => Err(refused(format!(
            "worker not ready within {}ms",
            timeout.as_millis()
        ))),
    }
}

/// Kills a launch that failed its handshake; the child leads its process group.
#[cfg(target_os = "linux")]
fn kill_failed_launch(child: Child) {
    if let Some(pid) = child.id() {
        kill_process_group(pid);
    }
    let mut child = child;
    let _ = child.start_kill();
}

#[cfg(target_os = "linux")]
fn spawn_bwrap_contained(
    policy: &ContainmentPolicy,
    spec: &WorkerSandboxSpec,
    paths: &ValidatedPaths,
    env: &BTreeMap<String, String>,
    program: &OsStr,
    program_args: &[OsString],
    io: SpawnIo,
) -> Result<Child, ContainmentError> {
    let mounts = worker_mounts(paths)?;
    let seccomp_file = create_seccomp_memfd(policy, false)?;
    let token_fd = launch_token_fd(spec)?;
    let (status_read, status_write) = std::io::pipe()?;
    let forwarder_pipe = paths
        .forwarder_bridge
        .as_ref()
        .map(|_| std::io::pipe())
        .transpose()?;

    let mut args: Vec<OsString> = vec![
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-net".into(),
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--clearenv".into(),
    ];
    if policy.disable_userns {
        args.push("--disable-userns".into());
    }
    append_mounts(&mut args, &mounts);
    args.push("--chdir".into());
    args.push(paths.worktree.as_os_str().to_owned());

    for (key, value) in env {
        args.push("--setenv".into());
        args.push(key.into());
        args.push(value.into());
    }
    let map = |fd: OwnedFd, child_fd: i32| FdMapping {
        parent_fd: fd,
        child_fd,
    };
    let mut mappings = vec![map(status_write.into(), STATUS_CHILD_FD)];
    if let Some(file) = seccomp_file {
        args.push("--seccomp".into());
        args.push(SECCOMP_CHILD_FD.to_string().into());
        mappings.push(map(file.into(), SECCOMP_CHILD_FD));
    }
    let has_token = token_fd.is_some();
    if let Some(fd) = token_fd {
        mappings.push(map(fd, TOKEN_CHILD_FD));
    }
    if let Some((read, write)) = forwarder_pipe {
        mappings.push(map(read.into(), FORWARDER_READY_READ_CHILD_FD));
        mappings.push(map(write.into(), FORWARDER_READY_WRITE_CHILD_FD));
    }

    let trampoline = build_fd_close_trampoline(&TrampolinePlan {
        allow_inherited_fds: &spec.allow_inherited_fds,
        max_rss_bytes: spec.max_rss_bytes,
        token: has_token,
        forwarder: paths
            .forwarder_bridge
            .as_deref()
            .zip(paths.egress_sock_path.as_deref()),
    });
    args.push("--".into());
    args.push("/bin/sh".into());
    args.push("-c".into());
    args.push(trampoline.into());
    args.push("--".into());
    args.push(program.to_owned());
    args.extend(program_args.iter().cloned());

    let mut cmd = match &spec.scope_join {
        Some(join) => {
            mappings.push(map(scope_join_fd(join)?, SCOPE_JOIN_CHILD_FD));
            let mut launcher = Command::new("/bin/sh");
            launcher
                .arg("-c")
                .arg(scope_join_launcher())
                .arg("--")
                .args(&spec.launcher_prefix)
                .arg(&policy.bwrap_binary);
            launcher
        }
        None => prefixed_command(&spec.launcher_prefix, policy.bwrap_binary.as_os_str()),
    };
    cmd.env_clear()
        .args(&args)
        .process_group(0)
        .stdin(io.stdin)
        .stdout(io.stdout)
        .stderr(io.stderr);
    cmd.fd_mappings(mappings)
        .map_err(|_| ContainmentError::InvalidSpec("colliding child fd mappings".into()))?;
    let child = cmd.spawn();
    // The command owns the daemon-side copies; they must close now or the status pipe never reports EOF.
    drop(cmd);
    let child = child?;

    let ready = await_launch_ready(status_read, LAUNCH_READY_TIMEOUT, spec.scope_join.as_ref());
    if let Err(error) = ready {
        kill_failed_launch(child);
        return Err(error);
    }
    Ok(child)
}

fn spawn_uncontained(
    spec: &WorkerSandboxSpec,
    paths: &ValidatedPaths,
    env: &BTreeMap<String, String>,
    program: &OsStr,
    program_args: &[OsString],
    io: SpawnIo,
) -> Result<Child, ContainmentError> {
    let mut cmd = prefixed_command(&spec.launcher_prefix, program);
    cmd.env_clear()
        .envs(env)
        .current_dir(&paths.worktree)
        .args(program_args)
        .process_group(0)
        .stdin(io.stdin)
        .stdout(io.stdout)
        .stderr(io.stderr);
    if let Some(token) = uncontained_token(spec)? {
        cmd.env(ENV_AGENT_TOKEN, token.as_str());
    }
    Ok(cmd.spawn()?)
}

fn prefixed_command(prefix: &[OsString], program: &OsStr) -> Command {
    match prefix.split_first() {
        Some((launcher, rest)) => {
            let mut cmd = Command::new(launcher);
            cmd.args(rest).arg(program);
            cmd
        }
        None => Command::new(program),
    }
}

/// Launches `program` contained; with [`WorkerSandboxSpec::scope_join`] the launcher joins the lease scope before
/// bubblewrap forks and the join records its [`JoinOutcome`] (any failure before the launcher could join is
/// `Refused`). A scope join is only ever honoured contained: it refuses the uncontained fallback before any exec.
pub fn launch_contained(
    policy: &ContainmentPolicy,
    spec: &WorkerSandboxSpec,
    program: impl AsRef<OsStr>,
    args: &[impl AsRef<OsStr>],
    io: SpawnIo,
) -> Result<ContainedChild, ContainmentError> {
    let launched = launch_contained_inner(policy, spec, program.as_ref(), args, io);
    if let (Err(_), Some(join)) = (&launched, &spec.scope_join) {
        join.settle(JoinOutcome::Refused);
    }
    launched
}

fn launch_contained_inner(
    policy: &ContainmentPolicy,
    spec: &WorkerSandboxSpec,
    program: &OsStr,
    args: &[impl AsRef<OsStr>],
    io: SpawnIo,
) -> Result<ContainedChild, ContainmentError> {
    let paths = validate_spec(policy, spec)?;
    let env = collect_sandbox_env(spec, &paths);
    let program_args: Vec<OsString> = args.iter().map(|a| a.as_ref().to_owned()).collect();

    match probe_containment_available(policy) {
        Ok(_probe) => {
            #[cfg(target_os = "linux")]
            {
                let child =
                    spawn_bwrap_contained(policy, spec, &paths, &env, program, &program_args, io)?;
                Ok(ContainedChild {
                    child,
                    mode: ContainmentMode::Contained,
                })
            }
            #[cfg(not(target_os = "linux"))]
            {
                unreachable!("probe_containment_available only succeeds on Linux")
            }
        }
        Err(unavailable) => {
            let allow_uncontained =
                policy.allow_uncontained_local_workers || spec.allow_uncontained_local_workers;
            if !allow_uncontained {
                return Err(unavailable);
            }
            if spec.scope_join.is_some() {
                return Err(ContainmentError::JoinRefused {
                    reason: format!("a lease scope join needs bubblewrap: {unavailable}"),
                });
            }
            tracing::warn!(
                audit = true,
                agent_id = %spec.agent_id,
                reason = %unavailable,
                "launching uncontained local worker because allow_uncontained_local_workers is explicitly enabled"
            );
            let child = spawn_uncontained(spec, &paths, &env, program, &program_args, io)?;
            Ok(ContainedChild {
                child,
                mode: ContainmentMode::UncontainedOverride,
            })
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        state_dir: PathBuf,
        worktree: PathBuf,
        sock_dir: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let id = uuid::Uuid::now_v7().simple().to_string();
            // Short root keeps bound socket paths under SUN_LEN.
            let root = PathBuf::from(format!("/tmp/akc-{}", &id[id.len() - 8..]));
            let state_dir = root.join("state");
            let worktree = root.join("worktree");
            std::fs::create_dir_all(&state_dir).expect("state dir");
            std::fs::create_dir_all(&worktree).expect("worktree");
            std::fs::write(state_dir.join(SESSION_TOKEN_FILE), "secret").expect("session token");
            let sock_dir = ensure_agent_socket_dir(&state_dir, "agent-w1").expect("sock dir");
            Self {
                root,
                state_dir,
                worktree,
                sock_dir,
            }
        }

        fn spec(&self, worktree: &Path) -> WorkerSandboxSpec {
            WorkerSandboxSpec::new("agent-w1", worktree, &self.sock_dir)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn plan(
        policy: &ContainmentPolicy,
        spec: &WorkerSandboxSpec,
    ) -> Result<Vec<Mount>, ContainmentError> {
        worker_mounts(&validate_spec(policy, spec)?)
    }

    fn assert_invalid(spec: &WorkerSandboxSpec) {
        assert!(matches!(
            plan(&ContainmentPolicy::new(), spec),
            Err(ContainmentError::InvalidSpec(_))
        ));
    }

    #[test]
    fn rejects_agent_id_traversal_and_state_dir_root_exposure() {
        let fx = Fixture::new();
        assert!(agent_socket_dir(&fx.state_dir, "").is_err());
        assert!(agent_socket_dir(&fx.state_dir, "..").is_err());
        assert!(agent_socket_dir(&fx.state_dir, "../escape").is_err());
        assert!(agent_socket_dir(&fx.state_dir, "a/b").is_err());

        assert_invalid(&WorkerSandboxSpec::new(
            "agent-w1",
            &fx.worktree,
            &fx.state_dir,
        ));
        assert_invalid(&fx.spec(&fx.worktree).with_allowed_ro_path(&fx.state_dir));
        assert_invalid(
            &fx.spec(&fx.worktree)
                .with_network_mode(NetworkMode::EgressProxy {
                    egress_sock_path: fx.state_dir.join("egress.sock"),
                }),
        );
        assert!(plan(&ContainmentPolicy::new(), &fx.spec(&fx.worktree)).is_ok());
    }

    #[test]
    fn refuses_workspace_containing_nested_state_dir() {
        let fx = Fixture::new();
        let nested_state = fx.worktree.join("deep").join(".akort");
        std::fs::create_dir_all(&nested_state).expect("nested state");
        std::fs::write(nested_state.join(SESSION_TOKEN_FILE), "secret").expect("token");
        let nested_sock_dir = ensure_agent_socket_dir(&nested_state, "agent-w1").expect("sock dir");
        assert_invalid(&WorkerSandboxSpec::new(
            "agent-w1",
            &fx.worktree,
            &nested_sock_dir,
        ));
        assert_invalid(&fx.spec(&fx.root));
    }

    #[test]
    fn refuses_mounts_overlapping_state_dir_in_either_direction() {
        let fx = Fixture::new();
        let inside_state = fx.state_dir.join("inside");
        std::fs::create_dir_all(&inside_state).expect("inside state");
        assert_invalid(&fx.spec(&fx.state_dir));
        assert_invalid(&fx.spec(&inside_state));
        assert_invalid(&fx.spec(&fx.worktree).with_allowed_ro_path(&inside_state));
        assert_invalid(&fx.spec(&fx.worktree).with_allowed_ro_path(&fx.root));
        let policy = ContainmentPolicy::new().with_extra_ro_path(&inside_state);
        assert!(matches!(
            plan(&policy, &fx.spec(&fx.worktree)),
            Err(ContainmentError::InvalidSpec(_))
        ));
    }

    #[test]
    fn refuses_symlinked_path_to_state_dir_after_canonicalization() {
        let fx = Fixture::new();
        let link = fx.root.join("innocent");
        std::os::unix::fs::symlink(&fx.state_dir, &link).expect("symlink");
        assert_invalid(&fx.spec(&link));
        assert_invalid(&fx.spec(&fx.worktree).with_allowed_ro_path(&link));
        let token_link = fx.sock_dir.join("mcp.sock");
        std::os::unix::fs::symlink(fx.state_dir.join(SESSION_TOKEN_FILE), &token_link)
            .expect("token symlink");
        assert_invalid(&fx.spec(&fx.worktree).with_mcp_sock_path(&token_link));
    }

    #[test]
    fn binds_agent_sockets_as_single_files_never_their_directory() {
        let fx = Fixture::new();
        let mcp_sock = fx.sock_dir.join("mcp.sock");
        let egress_sock = fx.sock_dir.join("egress.sock");
        let _mcp = std::os::unix::net::UnixListener::bind(&mcp_sock).expect("bind mcp");
        let _egress = std::os::unix::net::UnixListener::bind(&egress_sock).expect("bind egress");
        let spec = fx
            .spec(&fx.worktree)
            .with_mcp_sock_path(&mcp_sock)
            .with_network_mode(NetworkMode::EgressProxy {
                egress_sock_path: egress_sock.clone(),
            });
        let mounts = plan(&ContainmentPolicy::new(), &spec).expect("valid spec");
        let mut args = Vec::new();
        append_mounts(&mut args, &mounts);

        let sock_dir = std::fs::canonicalize(&fx.sock_dir).expect("canon sock dir");
        let state_dir = std::fs::canonicalize(&fx.state_dir).expect("canon state dir");
        for sock in [sock_dir.join("mcp.sock"), sock_dir.join("egress.sock")] {
            assert!(args.windows(3).any(|w| w[0] == "--bind"
                && w[1].as_os_str() == sock.as_os_str()
                && w[2].as_os_str() == sock.as_os_str()));
        }
        for arg in &args {
            let path = Path::new(arg);
            assert!(path != sock_dir && path != state_dir);
            if path.starts_with(&state_dir) {
                assert!(
                    is_unix_socket(path),
                    "non-socket state path mounted: {arg:?}"
                );
            }
        }
    }

    #[test]
    fn rw_paths_bind_writable_before_read_only_paths_and_never_over_state() {
        let fx = Fixture::new();
        let shared = fx.root.join("shared");
        let nested_ro = shared.join("objects");
        std::fs::create_dir_all(&nested_ro).expect("nested");
        let spec = fx
            .spec(&fx.worktree)
            .with_allowed_ro_path(&nested_ro)
            .with_allowed_rw_path(&shared);
        let mounts = plan(&ContainmentPolicy::new(), &spec).expect("valid spec");
        let rw = mounts
            .iter()
            .position(|mount| *mount == Mount::Bind(shared.clone()))
            .expect("rw bind");
        let ro = mounts
            .iter()
            .position(|mount| *mount == Mount::RoBind(nested_ro.clone()))
            .expect("ro bind");
        assert!(rw < ro, "a later rw bind would shadow the nested ro path");
        assert_eq!(
            WorkerSandboxSpec::new("a", &fx.worktree, &fx.sock_dir)
                .allowed_rw_paths
                .len(),
            0
        );

        assert_invalid(&fx.spec(&fx.worktree).with_allowed_rw_path(&fx.state_dir));
        assert_invalid(&fx.spec(&fx.worktree).with_allowed_rw_path(&fx.root));
        assert_invalid(&fx.spec(&fx.worktree).with_allowed_rw_path("/etc"));
        assert_invalid(
            &fx.spec(&fx.worktree)
                .with_allowed_rw_path(fx.root.join("absent")),
        );
    }

    #[test]
    fn refuses_state_dir_nested_under_system_bound_path() {
        let state_dir = std::fs::canonicalize("/usr/share").expect("system path");
        let mounts = os_ro_mounts();
        assert!(mounts.contains(&Mount::RoBind("/usr".into())));
        assert!(matches!(
            validate_mounts(&mounts, &state_dir, &[]),
            Err(ContainmentError::InvalidSpec(_))
        ));
        let unrelated = std::env::temp_dir().join("akort-not-mounted");
        assert!(validate_mounts(&mounts, &unrelated, &[]).is_ok());
    }

    fn private_dir(path: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path).expect("private dir");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        std::fs::canonicalize(path).expect("canon")
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o7777
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[test]
    fn binds_per_agent_home_read_write_at_same_path() {
        let fx = Fixture::new();
        assert!(agent_home_dir(&fx.state_dir, "../x").is_err());
        assert!(ensure_agent_home_dir(&fx.state_dir, "..").is_err());
        let state = std::fs::canonicalize(&fx.state_dir).expect("canon");
        set_mode(&private_dir(&state.join("agent-home")), 0o755);
        let home = ensure_agent_home_dir(&fx.state_dir, "agent-w1").expect("agent home");
        assert_eq!(home, state.join("agent-home").join("agent-w1"));
        assert_eq!(mode_of(&home), 0o700);
        assert_eq!(mode_of(home.parent().expect("parent")), 0o700);
        set_mode(&home, 0o777);
        assert_eq!(
            ensure_agent_home_dir(&fx.state_dir, "agent-w1").expect("re-ensure"),
            home
        );
        assert_eq!(mode_of(&home), 0o700);

        let mcp_sock = fx.sock_dir.join("mcp.sock");
        let _mcp = std::os::unix::net::UnixListener::bind(&mcp_sock).expect("bind mcp");
        let nested = private_dir(&home.join("projects"));
        let spec = fx
            .spec(&fx.worktree)
            .with_mcp_sock_path(&mcp_sock)
            .with_rw_path(&home)
            .with_rw_path(&nested);
        let mounts = plan(&ContainmentPolicy::new(), &spec).expect("valid rw spec");
        let mut args = Vec::new();
        append_mounts(&mut args, &mounts);
        for path in [&home, &nested] {
            assert!(args.windows(3).any(|w| w[0] == "--bind"
                && w[1].as_os_str() == path.as_os_str()
                && w[2].as_os_str() == path.as_os_str()));
        }
    }

    #[test]
    fn refuses_rw_path_outside_own_agent_home() {
        let fx = Fixture::new();
        let state = std::fs::canonicalize(&fx.state_dir).expect("canon");
        let other_home = ensure_agent_home_dir(&fx.state_dir, "agent-w2").expect("other home");
        let outside_state = private_dir(&fx.root.join("outside-state"));
        let worktree = std::fs::canonicalize(&fx.worktree).expect("canon");
        let inner_worktree = private_dir(&fx.worktree.join("inner"));
        let root = std::fs::canonicalize(&fx.root).expect("canon");
        let sock_dir = std::fs::canonicalize(&fx.sock_dir).expect("canon");
        for bad in [
            &outside_state,
            &worktree,
            &inner_worktree,
            &root,
            &state,
            &state.join("agent-home"),
            &other_home,
            &private_dir(&state.join("stray")),
            &sock_dir,
            &state.join("agent-sockets"),
            &state.join(SESSION_TOKEN_FILE),
            &PathBuf::from("/tmp"),
        ] {
            assert_invalid(&fx.spec(&fx.worktree).with_rw_path(bad));
        }
    }

    #[test]
    fn refuses_symlinked_agent_home_without_touching_target() {
        let fx = Fixture::new();
        let state = std::fs::canonicalize(&fx.state_dir).expect("canon");
        let target = private_dir(&fx.root.join("victim"));
        set_mode(&target, 0o755);
        let home_root = private_dir(&state.join("agent-home"));
        std::os::unix::fs::symlink(&target, home_root.join("agent-w1")).expect("symlink");
        assert!(ensure_agent_home_dir(&fx.state_dir, "agent-w1").is_err());
        assert_eq!(mode_of(&target), 0o755);
        assert_invalid(
            &fx.spec(&fx.worktree)
                .with_rw_path(home_root.join("agent-w1")),
        );
    }

    #[test]
    fn refuses_symlinked_agent_home_parent_without_touching_target() {
        let fx = Fixture::new();
        let state = std::fs::canonicalize(&fx.state_dir).expect("canon");
        let target = private_dir(&fx.root.join("victim-root"));
        set_mode(&target, 0o755);
        std::os::unix::fs::symlink(&target, state.join("agent-home")).expect("symlink");
        assert!(ensure_agent_home_dir(&fx.state_dir, "agent-w1").is_err());
        assert_eq!(mode_of(&target), 0o755);
        assert!(!target.join("agent-w1").exists());
        assert_invalid(
            &fx.spec(&fx.worktree)
                .with_rw_path(state.join("agent-home/agent-w1")),
        );
    }

    #[test]
    fn refuses_rw_path_symlink_escape_and_non_normalized_forms() {
        let fx = Fixture::new();
        let home = ensure_agent_home_dir(&fx.state_dir, "agent-w1").expect("agent home");
        let link = fx.root.join("home-link");
        std::os::unix::fs::symlink(&home, &link).expect("symlink");
        assert_invalid(&fx.spec(&fx.worktree).with_rw_path(&link));
        let escape = home.join("escape");
        std::os::unix::fs::symlink(&fx.state_dir, &escape).expect("symlink");
        assert_invalid(&fx.spec(&fx.worktree).with_rw_path(&escape));
        assert_invalid(&fx.spec(&fx.worktree).with_rw_path(home.join("../agent-w1")));
        assert_invalid(&fx.spec(&fx.worktree).with_rw_path("relative/home"));
        assert_invalid(&fx.spec(&fx.worktree).with_rw_path(home.join("missing")));
        let file = home.join("file");
        std::fs::write(&file, "x").expect("file");
        assert_invalid(&fx.spec(&fx.worktree).with_rw_path(&file));
    }

    #[test]
    fn refuses_group_or_world_writable_rw_path_chain() {
        let fx = Fixture::new();
        let home = ensure_agent_home_dir(&fx.state_dir, "agent-w1").expect("agent home");
        let nested = private_dir(&home.join("nested"));
        for dir in [home.parent().expect("parent"), &home, &nested] {
            for mode in [0o777, 0o770, 0o702] {
                set_mode(dir, mode);
                assert_invalid(&fx.spec(&fx.worktree).with_rw_path(&nested));
            }
            set_mode(dir, 0o700);
        }
        assert!(
            plan(
                &ContainmentPolicy::new(),
                &fx.spec(&fx.worktree).with_rw_path(&nested)
            )
            .is_ok()
        );
    }

    fn plan_script(token: bool, forwarder: bool) -> String {
        let bridge = PathBuf::from("/opt/it's/bridge");
        let sock = PathBuf::from("/run/egress.sock");
        build_fd_close_trampoline(&TrampolinePlan {
            allow_inherited_fds: &[9],
            max_rss_bytes: None,
            token,
            forwarder: forwarder.then_some((bridge.as_path(), sock.as_path())),
        })
    }

    #[test]
    fn trampoline_reads_token_before_sweep_and_signals_ready_last() {
        let script = plan_script(true, true);
        let at = |needle: &str| {
            script
                .find(needle)
                .unwrap_or_else(|| panic!("{needle}: {script}"))
        };
        let read = "IFS= read -r AKORT_AGENT_TOKEN <&3 && [ -n \"$AKORT_AGENT_TOKEN\" ] || exit 97; exec 3<&-;";
        assert!(script.starts_with(read), "{script}");
        assert!(at(read) < at("for f in /proc/self/fd/*"));
        assert!(at("for f in /proc/self/fd/*") < at("egress 127.0.0.1:3128"));
        assert!(at("egress 127.0.0.1:3128") < at("export HTTPS_PROXY="));
        assert!(at("export HTTPS_PROXY=") < at("export AKORT_AGENT_TOKEN;"));
        assert!(at("export AKORT_AGENT_TOKEN;") < at("printf R >&4"));
        let forwarder_cmd = &script[at("egress 127.0.0.1:3128")..at("export HTTPS_PROXY=")];
        assert!(forwarder_cmd.contains("4>&- 5>&- 9>&-"), "{forwarder_cmd}");
        assert!(at("printf R >&4") < at("exec 4>&-"));
        assert!(script.ends_with("exec 4>&-; exec \"$@\""), "{script}");
        assert!(script.contains("--ready-fd 6"), "{script}");
        assert!(script.contains("0|1|2|4|5|6|9)"), "{script}");
        assert!(script.contains(r"'/opt/it'\''s/bridge'"), "{script}");
        assert!(!script.contains(TEST_BEARER));
    }

    #[test]
    fn trampoline_without_token_or_forwarder_only_sweeps_and_signals() {
        let script = plan_script(false, false);
        assert!(!script.contains("AKORT_AGENT_TOKEN") && !script.contains("egress"));
        assert!(script.contains("0|1|2|4|9)"), "{script}");
        assert!(script.contains("printf R >&4"));
    }

    const TEST_BEARER: &str = "bearer-0123456789";

    #[test]
    fn sealed_token_fd_is_cloexec_sealed_and_reopens_at_offset_zero() {
        use rustix::fs::{SealFlags, fcntl_get_seals};
        use std::io::Read;
        let fd = seal_agent_token(TEST_BEARER).expect("seal");
        assert!(
            rustix::io::fcntl_getfd(&fd)
                .expect("getfd")
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        assert!(
            fcntl_get_seals(&fd)
                .expect("seals")
                .contains(SealFlags::WRITE | SealFlags::SEAL)
        );
        for _ in 0..2 {
            let copy = reopen_token_fd(&fd).expect("reopen");
            assert!(
                rustix::io::fcntl_getfd(&copy)
                    .expect("getfd")
                    .contains(rustix::io::FdFlags::CLOEXEC)
            );
            let mut text = String::new();
            std::fs::File::from(copy)
                .read_to_string(&mut text)
                .expect("read");
            assert_eq!(text, format!("{TEST_BEARER}\n"));
        }
        for bad in ["", "a\nb", "a\0b", "a\r"] {
            assert!(matches!(
                seal_agent_token(bad),
                Err(ContainmentError::InvalidSpec(_))
            ));
        }
    }

    #[test]
    fn bearer_never_enters_sandbox_env_and_token_sources_are_exclusive() {
        let fx = Fixture::new();
        let spec = fx.spec(&fx.worktree).with_agent_bearer_token(TEST_BEARER);
        let paths = validate_spec(&ContainmentPolicy::new(), &spec).expect("valid");
        let env = collect_sandbox_env(&spec, &paths);
        assert!(!env.values().any(|value| value.contains(TEST_BEARER)));
        assert!(!env.contains_key(ENV_AGENT_TOKEN));
        let both = spec.with_agent_token_fd(seal_agent_token(TEST_BEARER).expect("seal"));
        assert!(matches!(
            launch_token_fd(&both),
            Err(ContainmentError::InvalidSpec(_))
        ));
        assert_invalid(
            &fx.spec(&fx.worktree)
                .with_extra_env(ENV_AGENT_TOKEN, TEST_BEARER),
        );
    }

    #[test]
    fn refuses_reserved_inherited_fds_and_forwarder_without_egress_proxy() {
        let fx = Fixture::new();
        for fd in RESERVED_CHILD_FDS {
            assert_invalid(&fx.spec(&fx.worktree).with_allow_inherited_fd(fd));
        }
        assert!(
            plan(
                &ContainmentPolicy::new(),
                &fx.spec(&fx.worktree).with_allow_inherited_fd(9)
            )
            .is_ok()
        );
        assert_invalid(&fx.spec(&fx.worktree).with_egress_forwarder("/bin/sh"));
        let egress_sock = fx.sock_dir.join("egress.sock");
        let _egress = std::os::unix::net::UnixListener::bind(&egress_sock).expect("bind egress");
        let spec = fx
            .spec(&fx.worktree)
            .with_network_mode(NetworkMode::EgressProxy {
                egress_sock_path: egress_sock,
            })
            .with_egress_forwarder("/bin/sh");
        let mounts = plan(&ContainmentPolicy::new(), &spec).expect("valid forwarder spec");
        let bridge = std::fs::canonicalize("/bin/sh").expect("canon");
        assert!(mounts.contains(&Mount::RoBind(bridge)));
        assert_invalid(&spec.with_egress_forwarder("/nonexistent/bridge"));
    }

    /// The status bytes a launch wrote (writer held open unless `eof`), read with or without a scope join.
    fn status_outcome(
        bytes: &[u8],
        timeout: std::time::Duration,
        join: Option<&ScopeJoin>,
        eof: bool,
    ) -> Result<(), String> {
        use std::io::Write;
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writer.write_all(bytes).expect("write");
        if eof {
            drop(writer);
            return await_launch_ready(reader, timeout, join).map_err(|e| e.to_string());
        }
        let result = await_launch_ready(reader, timeout, join);
        drop(writer);
        result.map_err(|e| e.to_string())
    }

    fn unused_join() -> ScopeJoin {
        let (reader, _) = std::io::pipe().expect("pipe");
        ScopeJoin::new(reader.into())
    }

    #[test]
    fn launch_ready_accepts_only_the_ready_byte() {
        let short = std::time::Duration::from_millis(100);
        let long = std::time::Duration::from_secs(10);
        assert_eq!(status_outcome(b"R", long, None, false), Ok(()));
        let wrong = status_outcome(b"X", long, None, false).expect_err("wrong byte");
        assert!(wrong.contains("unexpected readiness byte"), "{wrong}");
        let timed_out = status_outcome(b"", short, None, false).expect_err("timeout");
        assert!(timed_out.contains("not ready within 100ms"), "{timed_out}");
        let eof = status_outcome(b"", long, None, true).expect_err("eof");
        assert!(eof.contains("exited before signalling readiness"), "{eof}");
    }

    #[test]
    fn scope_join_needs_its_acknowledgement_before_ready() {
        let short = std::time::Duration::from_millis(100);
        let long = std::time::Duration::from_secs(10);
        let joined = unused_join();
        assert_eq!(status_outcome(b"JR", long, Some(&joined), false), Ok(()));
        assert_eq!(joined.outcome(), Some(JoinOutcome::Joined));

        let refused = unused_join();
        let error = status_outcome(b"", long, Some(&refused), true).expect_err("eof before J");
        assert!(error.contains("lease scope join refused"), "{error}");
        assert_eq!(refused.outcome(), Some(JoinOutcome::Refused));

        let silent = unused_join();
        let error = status_outcome(b"", short, Some(&silent), false).expect_err("no J");
        assert!(error.contains("unacknowledged"), "{error}");
        assert_eq!(silent.outcome(), Some(JoinOutcome::Unconfirmed));

        // A bare ready byte is not a join: the launcher never ran.
        let skipped = unused_join();
        assert!(status_outcome(b"R", long, Some(&skipped), false).is_err());
        assert_eq!(skipped.outcome(), Some(JoinOutcome::Unconfirmed));

        let late = unused_join();
        let error = status_outcome(b"J", long, Some(&late), true).expect_err("joined, never ready");
        assert!(
            error.contains("exited before signalling readiness"),
            "{error}"
        );
        assert_eq!(late.outcome(), Some(JoinOutcome::Joined));
    }

    #[test]
    fn uncontained_token_prefers_direct_env_and_rejects_two_sources() {
        let fx = Fixture::new();
        let plain = fx.spec(&fx.worktree);
        assert!(uncontained_token(&plain).expect("none").is_none());
        let string = plain.clone().with_agent_bearer_token(TEST_BEARER);
        let token = uncontained_token(&string).expect("string").expect("token");
        assert_eq!(token.as_str(), TEST_BEARER);
        let fd = plain
            .clone()
            .with_agent_token_fd(seal_agent_token(TEST_BEARER).expect("seal"));
        let token = uncontained_token(&fd).expect("fd").expect("token");
        assert_eq!(token.as_str(), TEST_BEARER);
        let both = string.with_agent_token_fd(seal_agent_token(TEST_BEARER).expect("seal"));
        assert!(matches!(
            uncontained_token(&both),
            Err(ContainmentError::InvalidSpec(_))
        ));
    }

    #[test]
    fn refuses_launch_when_seccomp_filter_missing_for_arch() {
        assert!(matches!(
            require_seccomp_program(None),
            Err(ContainmentError::ContainmentUnavailable { .. })
        ));
        assert!(require_seccomp_program(build_seccomp_bpf()).is_ok());
    }
}

#[cfg(all(test, unix, not(target_os = "linux")))]
mod non_linux_tests {
    use super::*;

    #[test]
    fn local_trust_token_travels_in_direct_env_and_fds_fail_clearly() {
        let spec = WorkerSandboxSpec::new("agent-w1", "/tmp", "/tmp/agent-sockets/agent-w1")
            .with_agent_bearer_token("bearer-0123456789");
        let token = uncontained_token(&spec)
            .expect("string token")
            .expect("token");
        assert_eq!(token.as_str(), "bearer-0123456789");
        let fd_spec = WorkerSandboxSpec::new("agent-w1", "/tmp", "/tmp/agent-sockets/agent-w1")
            .with_agent_token_fd(
                rustix::fs::open(
                    "/dev/null",
                    rustix::fs::OFlags::RDONLY,
                    rustix::fs::Mode::empty(),
                )
                .expect("open"),
            );
        assert!(matches!(
            uncontained_token(&fd_spec),
            Err(ContainmentError::ContainmentUnavailable { .. })
        ));
    }
}
