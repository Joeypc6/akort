//! Agent Client Protocol runtimes on detached FIFO-backed hosts that outlive akortd (see `AcpLauncher`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::unix::pipe;
#[cfg(not(unix))]
mod pipe {
    pub type Sender = tokio::io::DuplexStream;
    pub type Receiver = tokio::io::DuplexStream;
}
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::Observed;
use super::replay::render_replay;
use super::shared_host::{HostBinding, HostLauncher, SharedHostSupervisor, StartedHost};
use crate::Io;
use crate::harness::pool::{
    LaunchSpec, PoolError, Prepared, ReattachRefused, Reattached, RuntimeAdapter, RuntimeClass,
    SessionBinding, SessionKey, SessionLaunch, TerminateOutcome, ToolCallEvent, TurnAccepted,
    TurnAttempt, TurnObserver, TurnOutcome, TurnReconcile, TurnRequest, in_process_launch,
    terminate_verified,
};
#[cfg(any(unix, test))]
use crate::process::ProcfsHost;
use crate::process::{Liveness, ProcessHost};

const PROTOCOL_VERSION: u64 = 1;
const URI_SCHEME: &str = "acp-fifo://";
const HOSTS_DIR: &str = "acp-hosts";
const HOST_FILE: &str = "host.json";
const BINDINGS_FILE: &str = "bindings.json";
const STDIN_FIFO: &str = "stdin";
const STDOUT_FIFO: &str = "stdout";
const STDERR_FILE: &str = "stderr.log";
const META_BIND_TOKEN: &str = "akort/sessionBindToken";

/// Launch settings for one ACP agent binary; `adapter_key` names the registration (`antigravity`, later `acp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpConfig {
    pub adapter_key: &'static str,
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Daemon state dir that owns `acp-hosts/`; `prepare` refuses without it.
    pub state_dir: Option<PathBuf>,
    /// Bound on handshake, `session/new` and `session/load`; prompts are unbounded.
    pub request_timeout: Duration,
    /// How long a SIGTERMed host this daemon started may take to exit before it is SIGKILLed.
    pub term_grace: Duration,
}

impl Default for AcpConfig {
    fn default() -> Self {
        Self {
            adapter_key: "antigravity",
            binary: PathBuf::from("agy"),
            args: vec!["acp".into()],
            env: BTreeMap::new(),
            state_dir: None,
            request_timeout: Duration::from_secs(30),
            term_grace: Duration::from_secs(5),
        }
    }
}

/// What the `initialize` handshake negotiated, persisted in `host.json` for reconnecting daemons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCapabilities {
    pub load_session: bool,
    pub multiplex_sessions: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostRecord {
    pid: u32,
    start_identity: String,
    capabilities: AcpCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BindingRecord {
    resume_attempt_id: String,
    session_gen: i64,
    session_bind_token: String,
    control_channel_uri: Option<String>,
    external_session_id: Option<String>,
}

impl BindingRecord {
    fn of(binding: &SessionBinding) -> Self {
        Self {
            resume_attempt_id: binding.resume_attempt_id.clone(),
            session_gen: binding.session_gen,
            session_bind_token: binding.session_bind_token.clone(),
            control_channel_uri: binding.control_channel_uri.clone(),
            external_session_id: None,
        }
    }

    fn host_binding(&self) -> HostBinding {
        HostBinding {
            binding: SessionBinding {
                resume_attempt_id: self.resume_attempt_id.clone(),
                session_gen: self.session_gen,
                session_bind_token: self.session_bind_token.clone(),
                control_channel_uri: self.control_channel_uri.clone(),
            },
            external_session_id: self.external_session_id.clone(),
        }
    }
}

/// One live ACP host connection; dropping it detaches from (never stops) the agent.
pub struct AcpHost {
    dir: PathBuf,
    record: HostRecord,
    conn: Arc<Conn>,
    child: Mutex<Option<Child>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for AcpHost {
    fn drop(&mut self) {
        for task in self.tasks.lock().drain(..) {
            task.abort();
        }
    }
}

impl AcpHost {
    pub fn capabilities(&self) -> AcpCapabilities {
        self.record.capabilities
    }

    fn uri(&self) -> String {
        uri_of(&self.dir)
    }
}

type Waiter = oneshot::Sender<Result<Value, String>>;

/// The JSON-RPC connection: writer, response waiters and the sessions whose updates it routes.
struct Conn {
    dir: PathBuf,
    writer: tokio::sync::Mutex<pipe::Sender>,
    waiters: Mutex<HashMap<String, Waiter>>,
    sessions: Mutex<HashMap<String, Arc<AcpSession>>>,
    observer: Option<Arc<dyn TurnObserver>>,
    closed: Mutex<Option<String>>,
    bindings_lock: Mutex<()>,
}

struct Queued {
    attempt: TurnAttempt,
    cancel_requested: bool,
}

#[derive(Default)]
struct Book {
    delivered: HashMap<String, TurnAccepted>,
    queue: VecDeque<Queued>,
    running: Option<TurnAttempt>,
}

struct AcpSession {
    agent_id: String,
    external_session_id: String,
    book: Mutex<Book>,
    prompts: mpsc::UnboundedSender<(TurnAttempt, Vec<Value>)>,
}

impl Conn {
    async fn send(&self, message: &Value) -> Result<(), PoolError> {
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        let mut writer = self.writer.lock().await;
        let written = async {
            writer.write_all(&line).await?;
            writer.flush().await
        };
        written
            .await
            .map_err(|error| PoolError::Launch(format!("acp: write to host: {error}")))
    }

    async fn request(
        &self,
        id: String,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, PoolError> {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().insert(id.clone(), tx);
        if let Some(reason) = self.closed.lock().clone() {
            self.waiters.lock().remove(&id);
            return Err(PoolError::Launch(format!("acp: host closed: {reason}")));
        }
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(error) = self.send(&message).await {
            self.waiters.lock().remove(&id);
            return Err(error);
        }
        let answered = match timeout {
            Some(limit) => match tokio::time::timeout(limit, rx).await {
                Ok(answered) => answered,
                Err(_) => {
                    self.waiters.lock().remove(&id);
                    return Err(PoolError::Launch(format!("acp: {method} timed out")));
                }
            },
            None => rx.await,
        };
        match answered {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => Err(PoolError::Launch(format!("acp: {method}: {error}"))),
            Err(_) => Err(PoolError::Launch(format!(
                "acp: host closed during {method}"
            ))),
        }
    }

    fn session(&self, external_session_id: &str) -> Option<Arc<AcpSession>> {
        self.sessions.lock().get(external_session_id).cloned()
    }

    fn bindings_path(&self) -> PathBuf {
        self.dir.join(BINDINGS_FILE)
    }

    fn read_bindings(&self) -> Result<Vec<BindingRecord>, PoolError> {
        match std::fs::read(self.bindings_path()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| PoolError::Launch(format!("acp: corrupt bindings: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(PoolError::Launch(format!("acp: read bindings: {error}"))),
        }
    }

    /// Read-modify-fsync-rename of `bindings.json` under one lock per connection.
    fn update_bindings(
        &self,
        change: impl FnOnce(&mut Vec<BindingRecord>),
    ) -> Result<(), PoolError> {
        let _guard = self.bindings_lock.lock();
        let mut records = self.read_bindings()?;
        change(&mut records);
        let bytes = serde_json::to_vec(&records)
            .map_err(|error| PoolError::Launch(format!("acp: encode bindings: {error}")))?;
        write_durably(&self.bindings_path(), &bytes)
            .map_err(|error| PoolError::Launch(format!("acp: write bindings: {error}")))
    }

    /// Tags `token`'s binding with the session the agent created or loaded for it.
    fn accept_binding(&self, token: &str, external_session_id: &str) -> Result<(), PoolError> {
        self.update_bindings(|records| {
            for record in records
                .iter_mut()
                .filter(|record| record.session_bind_token == token)
            {
                record.external_session_id = Some(external_session_id.to_owned());
            }
        })
    }

    fn close(&self, reason: String) {
        *self.closed.lock() = Some(reason.clone());
        for (_, waiter) in self.waiters.lock().drain() {
            let _ = waiter.send(Err(reason.clone()));
        }
    }
}

fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn uri_of(dir: &Path) -> String {
    format!("{URI_SCHEME}{}", dir.display())
}

fn dir_of(uri: &str) -> Option<PathBuf> {
    uri.strip_prefix(URI_SCHEME)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// `<kind>:<nonce>:<token>`, so a response read by a later daemon still names the binding it served.
fn request_id(kind: &str, token: &str) -> String {
    format!("{kind}:{}:{token}", uuid::Uuid::now_v7().simple())
}

/// Which host a session runs on: the account's shared host, or its own per-session host.
fn shared_slot(account_key: &str) -> String {
    format!("shared-{}", hex::encode(account_key))
}

fn session_slot(key: &SessionKey) -> String {
    format!(
        "session-{}-{}",
        hex::encode(&key.account_key),
        hex::encode(&key.agent_id)
    )
}

/// Spawns and reconnects FIFO-backed ACP hosts; the protocol half of [`SharedHostSupervisor`].
pub struct AcpLauncher {
    config: AcpConfig,
    process_host: Arc<dyn ProcessHost>,
    observer: Option<Arc<dyn TurnObserver>>,
    /// The launch spec of a per-session slot's next start; shared hosts never inherit one agent's spec.
    specs: Mutex<BTreeMap<String, LaunchSpec>>,
}

impl AcpLauncher {
    fn hosts_root(&self) -> Result<PathBuf, PoolError> {
        let state_dir = self.config.state_dir.as_ref().ok_or_else(|| {
            PoolError::LaunchRefused(format!(
                "{}: state_dir is not configured",
                self.config.adapter_key
            ))
        })?;
        Ok(state_dir.join(HOSTS_DIR).join(self.config.adapter_key))
    }

    /// Opens both pipes and starts the reader; the agent's own read-write ends keep them open.
    #[cfg(unix)]
    fn connect_pipes(&self, dir: &Path) -> Result<(Arc<Conn>, JoinHandle<()>), PoolError> {
        let io = |what: &str, error: std::io::Error| {
            PoolError::Launch(format!("acp: open {what} at {}: {error}", dir.display()))
        };
        let writer = pipe::OpenOptions::new()
            .open_sender(dir.join(STDIN_FIFO))
            .map_err(|error| io("stdin", error))?;
        let reader = pipe::OpenOptions::new()
            .open_receiver(dir.join(STDOUT_FIFO))
            .map_err(|error| io("stdout", error))?;
        let conn = Arc::new(Conn {
            dir: dir.to_owned(),
            writer: tokio::sync::Mutex::new(writer),
            waiters: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            observer: self.observer.clone(),
            closed: Mutex::new(None),
            bindings_lock: Mutex::new(()),
        });
        let task = tokio::spawn(read_loop(conn.clone(), reader));
        Ok((conn, task))
    }

    #[cfg(not(unix))]
    fn connect_pipes(&self, _dir: &Path) -> Result<(Arc<Conn>, JoinHandle<()>), PoolError> {
        Err(PoolError::Unsupported("ACP host transport"))
    }

    #[cfg(unix)]
    fn spawn_agent(&self, slot: &str, dir: &Path) -> Result<Child, PoolError> {
        let io = |what: &str, error: std::io::Error| {
            PoolError::Launch(format!("acp: {what} in {}: {error}", dir.display()))
        };
        std::fs::create_dir_all(dir).map_err(|error| io("create host dir", error))?;
        for fifo in [STDIN_FIFO, STDOUT_FIFO] {
            rustix::fs::mknodat(
                rustix::fs::CWD,
                dir.join(fifo),
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o600),
                0,
            )
            .map_err(|error| io("mkfifo", error.into()))?;
        }
        let read_write = |name: &str| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join(name))
        };
        let stdin = read_write(STDIN_FIFO).map_err(|error| io("open stdin", error))?;
        let stdout = read_write(STDOUT_FIFO).map_err(|error| io("open stdout", error))?;
        let stderr = std::fs::File::create(dir.join(STDERR_FILE))
            .map_err(|error| io("create stderr", error))?;
        let spec = self.specs.lock().get(slot).cloned();
        let cwd = spec
            .as_ref()
            .map(|spec| spec.cwd.as_path())
            .filter(|cwd| cwd.is_absolute())
            .unwrap_or(dir);
        let mut command = tokio::process::Command::new(&self.config.binary);
        command
            .args(&self.config.args)
            .envs(&self.config.env)
            .envs(spec.iter().flat_map(|spec| &spec.env))
            .current_dir(cwd)
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .process_group(0)
            .kill_on_drop(false);
        command.spawn().map_err(|error| {
            let message = format!("acp: spawn {}: {error}", self.config.binary.display());
            match error.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                    PoolError::LaunchRefused(message)
                }
                _ => PoolError::Launch(message),
            }
        })
    }

    #[cfg(unix)]
    async fn start_in(&self, slot: &str, dir: &Path) -> Result<Arc<AcpHost>, PoolError> {
        let mut child = self.spawn_agent(slot, dir).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(dir);
        })?;
        let identified = child
            .id()
            .and_then(|pid| Some((pid, ProcfsHost::start_identity(pid)?)));
        let connected = match identified {
            Some(_) => self.connect_pipes(dir),
            None => Err(PoolError::Launch("acp: host has no start identity".into())),
        };
        let handshake = match &connected {
            Ok((conn, _)) => self.handshake(conn).await,
            Err(error) => Err(error.clone()),
        };
        let recorded = handshake.and_then(|capabilities| {
            let (pid, start_identity) = identified
                .clone()
                .ok_or_else(|| PoolError::Launch("acp: host has no start identity".into()))?;
            let record = HostRecord {
                pid,
                start_identity,
                capabilities,
            };
            let bytes = serde_json::to_vec(&record)
                .map_err(|error| PoolError::Launch(format!("acp: encode host record: {error}")))?;
            write_durably(&dir.join(HOST_FILE), &bytes)
                .map_err(|error| PoolError::Launch(format!("acp: write host record: {error}")))?;
            Ok(record)
        });
        match (recorded, connected) {
            (Ok(record), Ok((conn, task))) => Ok(Arc::new(AcpHost {
                dir: dir.to_owned(),
                record,
                conn,
                child: Mutex::new(Some(child)),
                tasks: Mutex::new(vec![task]),
            })),
            (Err(error), connected) => {
                if let Ok((conn, task)) = connected {
                    conn.close("host failed to start".into());
                    task.abort();
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
                let _ = std::fs::remove_dir_all(dir);
                Err(error)
            }
            (Ok(_), Err(error)) => Err(error),
        }
    }

    #[cfg(not(unix))]
    async fn start_in(&self, _slot: &str, _dir: &Path) -> Result<Arc<AcpHost>, PoolError> {
        Err(PoolError::Unsupported("ACP host transport"))
    }

    async fn handshake(&self, conn: &Conn) -> Result<AcpCapabilities, PoolError> {
        let result = conn
            .request(
                request_id("init", "host"),
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false,
                    },
                }),
                Some(self.config.request_timeout),
            )
            .await?;
        if result.get("protocolVersion").and_then(Value::as_u64) != Some(PROTOCOL_VERSION) {
            return Err(PoolError::LaunchRefused(format!(
                "acp: unsupported protocolVersion {:?}",
                result.get("protocolVersion")
            )));
        }
        let agent = &result["agentCapabilities"];
        Ok(AcpCapabilities {
            load_session: agent["loadSession"].as_bool().unwrap_or(false),
            multiplex_sessions: agent["_meta"]["multiplexSessions"]
                .as_bool()
                .unwrap_or(false),
        })
    }

    /// SIGTERMs the identity-verified agent, then SIGKILLs a child of ours that outlives `term_grace`.
    async fn stop_host(&self, host: &AcpHost) -> Result<(), PoolError> {
        host.conn.close("host stopped".into());
        let launch = SessionLaunch {
            pid: Some(host.record.pid),
            start_identity: Some(host.record.start_identity.clone()),
            ..in_process_launch("host".into(), &SessionBinding::fresh(Prepared::default()))
        };
        terminate_verified(self.process_host.as_ref(), &launch)?;
        let child = host.child.lock().take();
        if let Some(mut child) = child
            && tokio::time::timeout(self.config.term_grace, child.wait())
                .await
                .is_err()
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        let _ = std::fs::remove_dir_all(&host.dir);
        Ok(())
    }
}

impl HostLauncher for AcpLauncher {
    type Handle = Arc<AcpHost>;

    fn start<'a>(
        &'a self,
        slot: &'a str,
        instance_id: &'a str,
    ) -> Io<'a, Result<StartedHost<Arc<AcpHost>>, PoolError>> {
        Box::pin(async move {
            let dir = self.hosts_root()?.join(slot).join(instance_id);
            let host = self.start_in(slot, &dir).await?;
            Ok(StartedHost {
                control_channel_uri: host.uri(),
                handle: host,
            })
        })
    }

    fn connect<'a>(&'a self, uri: &'a str) -> Io<'a, Result<Arc<AcpHost>, PoolError>> {
        Box::pin(async move {
            let dir = dir_of(uri)
                .filter(|dir| self.hosts_root().is_ok_and(|root| dir.starts_with(root)))
                .ok_or_else(|| PoolError::Launch(format!("acp: foreign host uri {uri}")))?;
            let record: HostRecord = std::fs::read(dir.join(HOST_FILE))
                .map_err(|error| PoolError::Launch(format!("acp: read host record: {error}")))
                .and_then(|bytes| {
                    serde_json::from_slice(&bytes).map_err(|error| {
                        PoolError::Launch(format!("acp: corrupt host record: {error}"))
                    })
                })?;
            if self
                .process_host
                .inspect(record.pid, &record.start_identity)
                != Liveness::Alive
            {
                return Err(PoolError::Launch(format!("acp: no live host at {uri}")));
            }
            let (conn, task) = self.connect_pipes(&dir)?;
            Ok(Arc::new(AcpHost {
                dir,
                record,
                conn,
                child: Mutex::new(None),
                tasks: Mutex::new(vec![task]),
            }))
        })
    }

    fn is_alive(&self, handle: &Arc<AcpHost>) -> bool {
        if handle.conn.closed.lock().is_some() {
            return false;
        }
        match handle.child.lock().as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => {
                self.process_host
                    .inspect(handle.record.pid, &handle.record.start_identity)
                    == Liveness::Alive
            }
        }
    }

    fn stop<'a>(&'a self, handle: &'a Arc<AcpHost>) -> Io<'a, Result<(), PoolError>> {
        Box::pin(self.stop_host(handle))
    }

    fn write_binding<'a>(
        &'a self,
        handle: &'a Arc<AcpHost>,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            handle.conn.update_bindings(|records| {
                records.retain(|record| record.session_bind_token != binding.session_bind_token);
                records.push(BindingRecord::of(binding));
            })
        })
    }

    fn bindings<'a>(
        &'a self,
        handle: &'a Arc<AcpHost>,
    ) -> Io<'a, Result<Vec<HostBinding>, PoolError>> {
        Box::pin(async move {
            Ok(handle
                .conn
                .read_bindings()?
                .iter()
                .map(BindingRecord::host_binding)
                .collect())
        })
    }

    fn remove_binding<'a>(
        &'a self,
        handle: &'a Arc<AcpHost>,
        session_bind_token: &'a str,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            handle.conn.update_bindings(|records| {
                records.retain(|record| record.session_bind_token != session_bind_token);
            })
        })
    }
}

/// Routes responses, answers agent requests and forwards the running turn's updates, in stream order.
async fn read_loop(conn: Arc<Conn>, reader: pipe::Receiver) {
    let mut lines = BufReader::new(reader).lines();
    let reason = loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    tracing::warn!(dir = %conn.dir.display(), "acp: skipping a non-JSON line");
                    continue;
                };
                handle_message(&conn, message).await;
            }
            Ok(None) => break "host closed its stdout".to_owned(),
            Err(error) => break format!("host read failed: {error}"),
        }
    };
    conn.close(reason.clone());
    let sessions: Vec<_> = conn.sessions.lock().drain().map(|(_, s)| s).collect();
    for session in sessions {
        settle_all(&conn, &session, TurnOutcome::Failed(reason.clone())).await;
    }
}

async fn handle_message(conn: &Conn, message: Value) {
    let method = message.get("method").and_then(Value::as_str);
    let id = message.get("id").cloned();
    match (method, id) {
        (Some(method), Some(id)) => {
            answer_agent_request(conn, method, id, &message["params"]).await
        }
        (Some("session/update"), None) => forward_update(conn, &message["params"]).await,
        (Some(_), None) => {}
        (None, Some(id)) => {
            let key = match &id {
                Value::String(id) => id.clone(),
                other => other.to_string(),
            };
            let outcome = match message.get("error") {
                Some(error) => Err(error.to_string()),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let waiter = conn.waiters.lock().remove(&key);
            match waiter {
                Some(waiter) => {
                    let _ = waiter.send(outcome);
                }
                None => adopt_orphan_response(conn, &key, outcome),
            }
        }
        (None, None) => {}
    }
}

/// A `session/new` or `session/load` answered after the daemon that sent it died still proves its binding's session.
fn adopt_orphan_response(conn: &Conn, id: &str, outcome: Result<Value, String>) {
    let mut parts = id.splitn(3, ':');
    let (Some("new"), Some(_nonce), Some(token)) = (parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    let Some(external) = outcome
        .ok()
        .and_then(|result| result["sessionId"].as_str().map(str::to_owned))
    else {
        return;
    };
    if let Err(error) = conn.accept_binding(token, &external) {
        tracing::warn!(%error, "acp: could not record an orphaned session/new");
    }
}

/// Deny-by-default client: permission requests pick a reject option, everything else is method-not-found.
async fn answer_agent_request(conn: &Conn, method: &str, id: Value, params: &Value) {
    let reply = match method {
        "session/request_permission" => {
            let options = params["options"].as_array().cloned().unwrap_or_default();
            let reject = ["reject_once", "reject_always"].iter().find_map(|kind| {
                options
                    .iter()
                    .find(|option| option["kind"] == *kind)
                    .and_then(|option| option["optionId"].as_str())
            });
            let outcome = match reject {
                Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
                None => json!({ "outcome": "cancelled" }),
            };
            json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("akort does not serve {method}") },
        }),
    };
    if let Err(error) = conn.send(&reply).await {
        tracing::warn!(method, %error, "acp: could not answer an agent request");
    }
}

async fn forward_update(conn: &Conn, params: &Value) {
    let Some(session) = params["sessionId"].as_str().and_then(|id| conn.session(id)) else {
        return;
    };
    let Some(observer) = &conn.observer else {
        return;
    };
    let Some(attempt) = session.book.lock().running.clone() else {
        return;
    };
    let update = &params["update"];
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") => {
            if let Some(text) = update["content"]["text"].as_str() {
                observer.on_text(&session.agent_id, &attempt, text).await;
            }
        }
        Some("tool_call") => {
            let call = ToolCallEvent {
                id: update["toolCallId"].as_str().unwrap_or_default().to_owned(),
                name: update["title"].as_str().unwrap_or_default().to_owned(),
                arguments_json: update
                    .get("rawInput")
                    .map_or_else(|| "{}".to_owned(), Value::to_string),
            };
            observer
                .on_tool_call(&session.agent_id, &attempt, call)
                .await;
        }
        _ => {}
    }
}

async fn settle(conn: &Conn, session: &AcpSession, attempt: &TurnAttempt, outcome: TurnOutcome) {
    {
        let mut book = session.book.lock();
        book.queue
            .retain(|queued| queued.attempt.intent_key != attempt.intent_key);
        if book.running.as_ref() == Some(attempt) {
            book.running = None;
        }
    }
    if let Some(observer) = &conn.observer {
        observer
            .on_turn_settled(&session.agent_id, attempt, outcome)
            .await;
    }
}

async fn settle_all(conn: &Conn, session: &AcpSession, outcome: TurnOutcome) {
    let pending: Vec<TurnAttempt> = session
        .book
        .lock()
        .queue
        .iter()
        .map(|queued| queued.attempt.clone())
        .collect();
    for attempt in pending {
        settle(conn, session, &attempt, outcome.clone()).await;
    }
}

/// Runs one session's prompts in delivery order; ACP allows one prompt in flight per session.
async fn pump(
    conn: Arc<Conn>,
    session: Arc<AcpSession>,
    mut prompts: mpsc::UnboundedReceiver<(TurnAttempt, Vec<Value>)>,
) {
    while let Some((attempt, prompt)) = prompts.recv().await {
        let cancelled = {
            let mut book = session.book.lock();
            let cancelled = book
                .queue
                .iter()
                .find(|queued| queued.attempt == attempt)
                .is_none_or(|queued| queued.cancel_requested);
            if !cancelled {
                book.running = Some(attempt.clone());
            }
            cancelled
        };
        if cancelled {
            settle(&conn, &session, &attempt, TurnOutcome::Cancelled).await;
            continue;
        }
        let answered = conn
            .request(
                request_id("prompt", &attempt.intent_key),
                "session/prompt",
                json!({ "sessionId": session.external_session_id, "prompt": prompt }),
                None,
            )
            .await;
        let outcome = match answered {
            Ok(result) => match result["stopReason"].as_str() {
                Some("cancelled") => TurnOutcome::Cancelled,
                Some("refusal") => TurnOutcome::Failed("agent refused the prompt".into()),
                Some(_) => TurnOutcome::Completed,
                None => TurnOutcome::Failed("session/prompt returned no stopReason".into()),
            },
            Err(error) => TurnOutcome::Failed(error.to_string()),
        };
        settle(&conn, &session, &attempt, outcome).await;
    }
}

fn prompt_blocks(turn: &TurnRequest) -> Vec<Value> {
    let mut blocks = Vec::with_capacity(2);
    if let Some(replay) = &turn.replay {
        blocks.push(json!({ "type": "text", "text": render_replay(replay) }));
    }
    blocks.push(json!({ "type": "text", "text": turn.text }));
    blocks
}

/// A generic ACP runtime; [`AntigravityAcp`] is its `antigravity` registration.
pub struct AcpRuntime {
    supervisor: SharedHostSupervisor<AcpLauncher>,
    /// Live hosts by control channel URI, whichever supervisor slot owns them.
    hosts: Mutex<HashMap<String, Arc<AcpHost>>>,
    /// Learned from the first handshake: whether this binary multiplexes sessions on one host.
    multiplex: Mutex<Option<bool>>,
}

pub type AntigravityAcp = AcpRuntime;

impl AcpRuntime {
    pub fn new(host: Arc<dyn ProcessHost>, config: AcpConfig) -> Self {
        Self::build(host, config, None)
    }

    fn build(
        process_host: Arc<dyn ProcessHost>,
        config: AcpConfig,
        observer: Option<Arc<dyn TurnObserver>>,
    ) -> Self {
        Self {
            supervisor: SharedHostSupervisor::new(AcpLauncher {
                config,
                process_host,
                observer,
                specs: Mutex::new(BTreeMap::new()),
            }),
            hosts: Mutex::new(HashMap::new()),
            multiplex: Mutex::new(None),
        }
    }

    pub fn with_observer(self, observer: Arc<dyn TurnObserver>) -> Self {
        let launcher = self.supervisor.launcher();
        Self::build(
            launcher.process_host.clone(),
            launcher.config.clone(),
            Some(observer),
        )
    }

    /// The sink its event stream reports turn events to.
    pub fn observer(&self) -> Option<&Arc<dyn TurnObserver>> {
        self.supervisor.launcher().observer.as_ref()
    }

    fn config(&self) -> &AcpConfig {
        &self.supervisor.launcher().config
    }

    /// The account's shared slot probes an unknown binary; once it is known not to multiplex, each session gets its own.
    fn slot_for(&self, key: &SessionKey) -> String {
        match *self.multiplex.lock() {
            Some(false) => session_slot(key),
            _ => shared_slot(&key.account_key),
        }
    }

    /// The supervisor slot named by a host URI, only if it is one `key` may own.
    fn slot_of(&self, key: &SessionKey, uri: &str) -> Option<String> {
        let slot = dir_of(uri)?.parent()?.file_name()?.to_str()?.to_owned();
        (slot == shared_slot(&key.account_key) || slot == session_slot(key)).then_some(slot)
    }

    fn host(&self, uri: Option<&str>) -> Result<Arc<AcpHost>, PoolError> {
        uri.and_then(|uri| self.hosts.lock().get(uri).cloned())
            .ok_or_else(|| PoolError::BindingMismatch("acp: binding names no live host".into()))
    }

    fn session_of(
        &self,
        launch: &SessionLaunch,
    ) -> Result<(Arc<AcpHost>, Arc<AcpSession>), PoolError> {
        let host = self.host(launch.control_channel_uri.as_deref())?;
        if let Some(reason) = host.conn.closed.lock().clone() {
            return Err(PoolError::Launch(format!("acp: host closed: {reason}")));
        }
        let session = host
            .conn
            .session(&launch.external_session_id)
            .ok_or_else(|| {
                PoolError::TurnRejected(format!(
                    "acp: session {} is not live in this daemon",
                    launch.external_session_id
                ))
            })?;
        Ok((host, session))
    }

    fn register(&self, host: &AcpHost, agent_id: &str, external_session_id: &str) {
        let mut sessions = host.conn.sessions.lock();
        if sessions.contains_key(external_session_id) {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let session = Arc::new(AcpSession {
            agent_id: agent_id.to_owned(),
            external_session_id: external_session_id.to_owned(),
            book: Mutex::new(Book::default()),
            prompts: tx,
        });
        sessions.insert(external_session_id.to_owned(), session.clone());
        host.tasks
            .lock()
            .push(tokio::spawn(pump(host.conn.clone(), session, rx)));
    }

    fn session_params(&self, spec: &LaunchSpec) -> Result<Value, PoolError> {
        if !spec.cwd.is_absolute() {
            return Err(PoolError::LaunchRefused(format!(
                "acp: session cwd {} is not absolute",
                spec.cwd.display()
            )));
        }
        Ok(json!({ "cwd": spec.cwd, "mcpServers": [] }))
    }

    async fn reserve(
        &self,
        key: &SessionKey,
        binding: &SessionBinding,
    ) -> Result<Arc<AcpHost>, PoolError> {
        let host = self.host(binding.control_channel_uri.as_deref())?;
        let slot = self.slot_of(key, &host.uri()).ok_or_else(|| {
            PoolError::BindingMismatch("acp: host belongs to another session".into())
        })?;
        if !host.capabilities().multiplex_sessions {
            let held = host.conn.read_bindings()?;
            if held.iter().any(|record| {
                record.external_session_id.is_some()
                    && record.session_bind_token != binding.session_bind_token
            }) {
                return Err(PoolError::BindingMismatch(
                    "acp: a single-session host already holds a session".into(),
                ));
            }
        }
        self.supervisor.reserve_binding(&slot, binding).await?;
        Ok(host)
    }
}

impl Observed for AcpRuntime {
    fn with_observer(self, observer: Arc<dyn TurnObserver>) -> Self {
        AcpRuntime::with_observer(self, observer)
    }
}

impl RuntimeAdapter for AcpRuntime {
    fn adapter_key(&self) -> &'static str {
        self.config().adapter_key
    }

    fn runtime_class(&self) -> RuntimeClass {
        RuntimeClass::Multiplexed
    }

    /// Ensures the session's reconnectable host; its URI is persisted before any session RPC.
    fn prepare<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
    ) -> Io<'a, Result<Prepared, PoolError>> {
        Box::pin(async move {
            let slot = self.slot_for(key);
            if slot != shared_slot(&key.account_key) {
                self.supervisor
                    .launcher()
                    .specs
                    .lock()
                    .insert(slot.clone(), spec.clone());
            }
            let instance = self.supervisor.ensure(&slot).await?;
            let host = instance.handle.clone();
            self.multiplex
                .lock()
                .get_or_insert(host.capabilities().multiplex_sessions);
            self.hosts
                .lock()
                .insert(instance.control_channel_uri.clone(), host);
            Ok(Prepared {
                control_channel_uri: Some(instance.control_channel_uri.clone()),
            })
        })
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            let mut params = self.session_params(spec)?;
            let host = self.reserve(key, binding).await?;
            let token = &binding.session_bind_token;
            params["_meta"] = json!({ META_BIND_TOKEN: token });
            let result = host
                .conn
                .request(
                    request_id("new", token),
                    "session/new",
                    params,
                    Some(self.config().request_timeout),
                )
                .await?;
            let external = result["sessionId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    PoolError::Launch("acp: session/new returned no sessionId".into())
                })?;
            host.conn.accept_binding(token, external)?;
            self.register(&host, &key.agent_id, external);
            Ok(in_process_launch(external.to_owned(), binding))
        })
    }

    /// Native `session/load` when negotiated; otherwise refuses before any RPC so the daemon replays a handoff.
    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        external_session_id: &'a str,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            let host = self.host(binding.control_channel_uri.as_deref())?;
            if !host.capabilities().load_session {
                return Err(PoolError::ResumeUnsupported(format!(
                    "{}: agent did not negotiate loadSession",
                    self.adapter_key()
                )));
            }
            let mut params = self.session_params(spec)?;
            self.reserve(key, binding).await?;
            let token = &binding.session_bind_token;
            params["sessionId"] = json!(external_session_id);
            params["_meta"] = json!({ META_BIND_TOKEN: token });
            host.conn
                .request(
                    request_id("load", token),
                    "session/load",
                    params,
                    Some(self.config().request_timeout),
                )
                .await?;
            host.conn.accept_binding(token, external_session_id)?;
            self.register(&host, &key.agent_id, external_session_id);
            Ok(in_process_launch(external_session_id.to_owned(), binding))
        })
    }

    fn reattach<'a>(
        &'a self,
        key: &'a SessionKey,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async move {
            let uri = binding
                .control_channel_uri
                .as_deref()
                .ok_or(ReattachRefused::NotReconnectable)?;
            let slot = self.slot_of(key, uri).ok_or(ReattachRefused::Mismatch)?;
            let target = self.supervisor.reattach(&slot, binding).await?;
            let host = target.instance.handle.clone();
            self.multiplex
                .lock()
                .get_or_insert(host.capabilities().multiplex_sessions);
            self.hosts.lock().insert(uri.to_owned(), host.clone());
            self.register(&host, &key.agent_id, &target.external_session_id);
            Ok(Reattached {
                launch: in_process_launch(target.external_session_id, binding),
                session_gen: binding.session_gen,
            })
        })
    }

    /// Stops a single-session host; on a multiplexing host only unbinds, since ACP has no session close.
    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async move {
            let Some(host) = launch
                .control_channel_uri
                .as_deref()
                .and_then(|uri| self.hosts.lock().get(uri).cloned())
            else {
                return Ok(TerminateOutcome::NotRunning);
            };
            let Some(slot) = dir_of(&host.uri())
                .and_then(|dir| Some(dir.parent()?.file_name()?.to_str()?.to_owned()))
            else {
                return Ok(TerminateOutcome::NotRunning);
            };
            let session = host
                .conn
                .sessions
                .lock()
                .remove(&launch.external_session_id);
            if let Some(session) = &session {
                settle_all(&host.conn, session, TurnOutcome::Cancelled).await;
            }
            if !host.capabilities().multiplex_sessions {
                self.hosts.lock().remove(&host.uri());
                return Ok(match self.supervisor.remove(&slot).await? {
                    true => TerminateOutcome::Signaled,
                    false => TerminateOutcome::NotRunning,
                });
            }
            let held = self
                .supervisor
                .launcher()
                .bindings(&host)
                .await?
                .into_iter()
                .find(|held| held.binding.session_bind_token == launch.session_bind_token);
            let unbound = match held {
                Some(held) => self.supervisor.unbind(&slot, &held.binding).await?,
                None => false,
            };
            Ok(match unbound || session.is_some() {
                true => TerminateOutcome::Signaled,
                false => TerminateOutcome::NotRunning,
            })
        })
    }

    fn deliver_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        turn: &'a TurnRequest,
    ) -> Io<'a, Result<TurnAccepted, PoolError>> {
        Box::pin(async move {
            let (_, session) = self.session_of(launch)?;
            let mut book = session.book.lock();
            if let Some(accepted) = book.delivered.get(&turn.attempt.intent_key) {
                return Ok(accepted.clone());
            }
            let accepted = TurnAccepted {
                runtime_ack_id: format!(
                    "acp:{}:{}",
                    session.external_session_id,
                    uuid::Uuid::now_v7()
                ),
            };
            session
                .prompts
                .send((turn.attempt.clone(), prompt_blocks(turn)))
                .map_err(|_| PoolError::Launch("acp: session pump stopped".into()))?;
            book.queue.push_back(Queued {
                attempt: turn.attempt.clone(),
                cancel_requested: false,
            });
            book.delivered
                .insert(turn.attempt.intent_key.clone(), accepted.clone());
            Ok(accepted)
        })
    }

    fn reconcile_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        intent_key: &'a str,
    ) -> Io<'a, TurnReconcile> {
        Box::pin(async move {
            let Ok((_, session)) = self.session_of(launch) else {
                return TurnReconcile::Unknown(format!(
                    "acp session {} is not live in this daemon",
                    launch.external_session_id
                ));
            };
            match session.book.lock().delivered.get(intent_key) {
                Some(accepted) => TurnReconcile::Accepted(accepted.clone()),
                None => TurnReconcile::NotExecuted,
            }
        })
    }

    /// A queued attempt settles `Cancelled` without running; the running one gets `session/cancel`.
    fn cancel_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        attempt: &'a TurnAttempt,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let (host, session) = self.session_of(launch)?;
            let running = {
                let mut book = session.book.lock();
                let Some(queued) = book
                    .queue
                    .iter_mut()
                    .find(|queued| queued.attempt == *attempt)
                else {
                    return Ok(());
                };
                queued.cancel_requested = true;
                book.running.as_ref() == Some(attempt)
            };
            if running {
                host.conn
                    .send(&json!({
                        "jsonrpc": "2.0",
                        "method": "session/cancel",
                        "params": { "sessionId": session.external_session_id },
                    }))
                    .await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_uris_round_trip_and_slots_are_scoped_to_their_key() {
        let runtime = AcpRuntime::new(Arc::new(ProcfsHost), AcpConfig::default());
        let key = SessionKey {
            agent_id: "agent/1".into(),
            harness_key: "h".into(),
            provider_key: "p".into(),
            account_key: "acct:a".into(),
        };
        let other = SessionKey {
            agent_id: "agent-2".into(),
            ..key.clone()
        };
        let root = PathBuf::from("/state/acp-hosts/antigravity");
        let shared = uri_of(&root.join(shared_slot("acct:a")).join("i1"));
        let own = uri_of(&root.join(session_slot(&key)).join("i2"));
        assert_eq!(dir_of(&own), Some(root.join(session_slot(&key)).join("i2")));
        assert_eq!(runtime.slot_of(&key, &shared), Some(shared_slot("acct:a")));
        assert_eq!(runtime.slot_of(&key, &own), Some(session_slot(&key)));
        assert_eq!(runtime.slot_of(&other, &own), None);
        assert_eq!(runtime.slot_of(&key, "uds:///run/x.sock"), None);
        assert_eq!(dir_of("acp-fifo://relative/dir"), None);
    }

    #[test]
    fn orphaned_session_new_ids_carry_their_bind_token() {
        let id = request_id("new", "bind:0190-abc:x");
        let parts: Vec<_> = id.splitn(3, ':').collect();
        assert_eq!((parts[0], parts[2]), ("new", "bind:0190-abc:x"));
    }

    #[tokio::test]
    async fn prepare_refuses_without_a_state_dir() {
        let runtime = AcpRuntime::new(Arc::new(ProcfsHost), AcpConfig::default());
        let key = SessionKey {
            agent_id: "a".into(),
            harness_key: "h".into(),
            provider_key: "p".into(),
            account_key: "acct".into(),
        };
        assert!(matches!(
            runtime.prepare(&key, &LaunchSpec::default()).await,
            Err(PoolError::LaunchRefused(_))
        ));
    }
}
