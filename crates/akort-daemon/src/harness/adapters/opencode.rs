//! `opencode serve` v2 HTTP: one detached, reconnectable host per account multiplexing every session.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use bytes::Bytes;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::task::AbortHandle;

use super::Observed;
use super::shared_host::{
    HostBinding, HostInstance, HostLauncher, SharedHostSupervisor, StartedHost,
};
use crate::Io;
use crate::harness::pool::{
    HandoffReplay, LaunchSpec, PoolError, Prepared, ReattachRefused, Reattached, RuntimeAdapter,
    RuntimeClass, SessionBinding, SessionKey, SessionLaunch, TerminateOutcome, ToolCallEvent,
    TurnAccepted, TurnAttempt, TurnObserver, TurnOutcome, TurnReconcile, TurnRequest,
    terminate_verified,
};
use crate::mcp::advisories::{CallUsage, SampleSession, UsageSample};
use crate::process::{Liveness, ProcessHost, ProcfsHost};

const ACCEPTED_INTENTS_KEPT: usize = 256;
const BASIC_USER: &str = "opencode";
const PASSWORD_FILE: &str = "password";
const BINDINGS_FILE: &str = "bindings.json";

/// Launch settings for the shared `opencode serve` host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeConfig {
    pub binary: PathBuf,
    /// Per-instance directories (password, binding sidecar, serve log) live under here and must outlive akortd.
    pub state_dir: PathBuf,
    /// Extra environment for the host, e.g. `XDG_DATA_HOME` to isolate one account's opencode data.
    pub env: BTreeMap<String, String>,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
}

impl Default for OpenCodeConfig {
    fn default() -> Self {
        let state_root = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")))
            .unwrap_or_else(std::env::temp_dir);
        Self {
            binary: PathBuf::from("opencode"),
            state_dir: state_root.join("akort/opencode"),
            env: BTreeMap::new(),
            startup_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(30),
        }
    }
}

/// The verified identity of a running host process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPid {
    pub pid: u32,
    pub start_identity: String,
}

/// The OS-process half of a host; the HTTP protocol stays in this module.
pub trait ServeBackend: Send + Sync + 'static {
    /// Starts a detached `opencode serve` listening on `127.0.0.1:port` that accepts `password`.
    fn start<'a>(
        &'a self,
        workdir: &'a Path,
        port: u16,
        password: &'a str,
        env: &'a BTreeMap<String, String>,
    ) -> Io<'a, Result<(), PoolError>>;

    /// The identity of `pid` (as the host reports it from `/api/info`) if it is running now.
    fn identify(&self, pid: u32) -> Option<HostPid>;

    fn is_alive(&self, pid: &HostPid) -> bool;

    fn stop<'a>(&'a self, pid: &'a HostPid) -> Io<'a, Result<(), PoolError>>;
}

/// Spawns the real `opencode` binary in its own process group so it outlives akortd.
pub struct ProcessServe {
    binary: PathBuf,
    host: Arc<dyn ProcessHost>,
}

impl ProcessServe {
    pub fn new(binary: PathBuf, host: Arc<dyn ProcessHost>) -> Self {
        Self { binary, host }
    }
}

impl ServeBackend for ProcessServe {
    fn start<'a>(
        &'a self,
        workdir: &'a Path,
        port: u16,
        password: &'a str,
        env: &'a BTreeMap<String, String>,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(workdir.join("serve.log"))
                .map_err(|err| PoolError::Launch(format!("opening serve log: {err}")))?;
            let log_err = log
                .try_clone()
                .map_err(|err| PoolError::Launch(format!("opening serve log: {err}")))?;
            let mut command = std::process::Command::new(&self.binary);
            command
                .args(["serve", "--hostname", "127.0.0.1", "--port"])
                .arg(port.to_string())
                .current_dir(workdir)
                .envs(env)
                .env("OPENCODE_SERVER_PASSWORD", password)
                .stdin(std::process::Stdio::null())
                .stdout(log)
                .stderr(log_err);
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
            let mut child = command
                .spawn()
                .map_err(|err| launch_io_error(format!("spawning {:?}", self.binary), &err))?;
            // Reaps the host if it exits while akortd lives; after akortd exits, init adopts it.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        })
    }

    fn identify(&self, pid: u32) -> Option<HostPid> {
        let start_identity = ProcfsHost::start_identity(pid)?;
        Some(HostPid {
            pid,
            start_identity,
        })
    }

    fn is_alive(&self, pid: &HostPid) -> bool {
        self.host.inspect(pid.pid, &pid.start_identity) == Liveness::Alive
    }

    fn stop<'a>(&'a self, pid: &'a HostPid) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let host_process = SessionLaunch {
                pid: Some(pid.pid),
                start_identity: Some(pid.start_identity.clone()),
                external_session_id: String::new(),
                control_channel_uri: None,
                session_bind_token: String::new(),
                process_group_token: None,
            };
            terminate_verified(self.host.as_ref(), &host_process).map(|_| ())
        })
    }
}

type HttpClient = Client<HttpConnector, Full<Bytes>>;

fn new_client() -> HttpClient {
    Client::builder(TokioExecutor::new())
        .pool_timer(TokioTimer::new())
        .build(HttpConnector::new())
}

/// ENOENT/EACCES cannot be fixed by retrying, so they refuse the launch; other I/O errors are transient.
fn launch_io_error(what: String, err: &std::io::Error) -> PoolError {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    let detail = format!("opencode: {what}: {err}");
    match err.kind() {
        NotFound | PermissionDenied => PoolError::LaunchRefused(detail),
        _ => PoolError::Launch(detail),
    }
}

/// `http://127.0.0.1:{port}#{instance_id}` split into its base URL and instance id.
fn parse_host_uri(uri: &str) -> Option<(String, String)> {
    let (base, instance) = uri.split_once('#')?;
    let parsed: Uri = base.parse().ok()?;
    let valid = parsed.scheme_str() == Some("http")
        && parsed.host() == Some("127.0.0.1")
        && parsed.port_u16().is_some()
        && !instance.is_empty()
        && instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| (base.trim_end_matches('/').to_owned(), instance.to_owned()))
}

fn digest_hex(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    hex::encode(&hasher.finalize()[..16])
}

/// The session id a binding's first launch creates, so a retried create is idempotent host-side.
fn session_id_for(binding: &SessionBinding) -> String {
    format!("ses_akort_{}", digest_hex(&[&binding.session_bind_token]))
}

/// The prompt id for `intent_key` in a session; opencode dedupes on it, so retries never replay input.
fn message_id_for(external_session_id: &str, intent_key: &str) -> String {
    format!(
        "msg_akort_{}",
        digest_hex(&[external_session_id, intent_key])
    )
}

fn session_title(agent_id: &str, binding: &SessionBinding) -> String {
    format!("akort {agent_id} {}", binding.session_bind_token)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredBinding {
    resume_attempt_id: String,
    session_gen: i64,
    session_bind_token: String,
    control_channel_uri: Option<String>,
}

impl From<&SessionBinding> for StoredBinding {
    fn from(binding: &SessionBinding) -> Self {
        Self {
            resume_attempt_id: binding.resume_attempt_id.clone(),
            session_gen: binding.session_gen,
            session_bind_token: binding.session_bind_token.clone(),
            control_channel_uri: binding.control_channel_uri.clone(),
        }
    }
}

impl From<StoredBinding> for SessionBinding {
    fn from(stored: StoredBinding) -> Self {
        Self {
            resume_attempt_id: stored.resume_attempt_id,
            session_gen: stored.session_gen,
            session_bind_token: stored.session_bind_token,
            control_channel_uri: stored.control_channel_uri,
        }
    }
}

fn akort_tag(agent_id: &str, binding: &SessionBinding) -> Value {
    json!({
        "agent_id": agent_id,
        "resume_attempt_id": binding.resume_attempt_id,
        "session_gen": binding.session_gen,
        "session_bind_token": binding.session_bind_token,
    })
}

fn tag_matches(session: &Value, binding: &SessionBinding) -> bool {
    let tag = &session["metadata"]["akort"];
    tag["session_bind_token"] == binding.session_bind_token.as_str()
        && tag["session_gen"] == binding.session_gen
        && tag["resume_attempt_id"] == binding.resume_attempt_id.as_str()
}

/// An authenticated connection to one host instance.
pub struct OpenCodeHost {
    base: String,
    authorization: HeaderValue,
    dir: PathBuf,
    pid: HostPid,
    client: HttpClient,
    timeout: Duration,
}

struct HttpReply {
    status: StatusCode,
    body: Bytes,
}

impl HttpReply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn ok(self, what: &str) -> Result<Value, PoolError> {
        self.classified(what, PoolError::Launch)
    }

    /// Like [`Self::ok`] for session launch RPCs, where a 4xx is a permanent launch refusal.
    fn launch_ok(self, what: &str) -> Result<Value, PoolError> {
        self.classified(what, PoolError::LaunchRefused)
    }

    /// Like [`Self::ok`] for turn-time RPCs, where a 4xx is a permanent turn rejection.
    fn turn_ok(self, what: &str) -> Result<Value, PoolError> {
        self.classified(what, PoolError::TurnRejected)
    }

    fn classified(
        self,
        what: &str,
        client_error: fn(String) -> PoolError,
    ) -> Result<Value, PoolError> {
        if self.status.is_success() {
            return Ok(self.json());
        }
        let snippet: String = String::from_utf8_lossy(&self.body)
            .chars()
            .take(300)
            .collect();
        let detail = format!("{what}: HTTP {}: {snippet}", self.status);
        let retryable = self.status.is_server_error()
            || matches!(
                self.status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
            );
        Err(if retryable {
            PoolError::Launch(detail)
        } else {
            client_error(detail)
        })
    }
}

fn authorization(password: &str) -> Result<HeaderValue, PoolError> {
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("{BASIC_USER}:{password}"));
    let mut value = HeaderValue::from_str(&format!("Basic {encoded}"))
        .map_err(|_| PoolError::Launch("host password is not a valid header value".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

impl OpenCodeHost {
    fn request_builder(&self, method: Method, path: &str) -> http::request::Builder {
        Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header(AUTHORIZATION, self.authorization.clone())
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<HttpReply, PoolError> {
        call(
            &self.client,
            self.request_builder(method, path),
            body,
            self.timeout,
        )
        .await
    }

    async fn info_pid(&self) -> Result<u32, PoolError> {
        let info = self
            .call(Method::GET, "/api/info", None)
            .await?
            .ok("info")?;
        info["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .ok_or_else(|| PoolError::Launch("host info has no pid".into()))
    }

    async fn session(&self, session_id: &str) -> Result<Option<Value>, PoolError> {
        let reply = self
            .call(Method::GET, &format!("/api/session/{session_id}"), None)
            .await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(reply.ok("get session")?["data"].take()))
    }

    /// Whether the host holds the prompt `message_id`, delivered or still queued in the inbox.
    async fn holds_message(&self, session_id: &str, message_id: &str) -> Result<bool, PoolError> {
        let reply = self
            .call(
                Method::GET,
                &format!("/api/session/{session_id}/message/{message_id}"),
                None,
            )
            .await?;
        if reply.status.is_success() {
            return Ok(true);
        }
        if reply.status != StatusCode::NOT_FOUND {
            reply.turn_ok("get message")?;
        }
        let inbox = self
            .call(
                Method::GET,
                &format!("/api/session/{session_id}/inbox"),
                None,
            )
            .await?
            .turn_ok("get inbox")?;
        Ok(inbox["data"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == message_id))
    }

    fn read_bindings(&self) -> Result<Vec<StoredBinding>, PoolError> {
        match std::fs::read(self.dir.join(BINDINGS_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|err| PoolError::Launch(format!("corrupt binding sidecar: {err}"))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(PoolError::Launch(format!("reading binding sidecar: {err}"))),
        }
    }

    fn write_bindings(&self, bindings: &[StoredBinding]) -> Result<(), PoolError> {
        let bytes = serde_json::to_vec(bindings)
            .map_err(|err| PoolError::Launch(format!("encoding bindings: {err}")))?;
        write_durably(&self.dir, BINDINGS_FILE, &bytes)
    }
}

async fn call(
    client: &HttpClient,
    builder: http::request::Builder,
    body: Option<&Value>,
    timeout: Duration,
) -> Result<HttpReply, PoolError> {
    let bytes = match body {
        Some(body) => Bytes::from(
            serde_json::to_vec(body)
                .map_err(|err| PoolError::Launch(format!("encoding request: {err}")))?,
        ),
        None => Bytes::new(),
    };
    let request = builder
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(bytes))
        .map_err(|err| PoolError::Launch(format!("building request: {err}")))?;
    let exchange = async {
        let response = client
            .request(request)
            .await
            .map_err(|err| PoolError::Launch(format!("request failed: {err}")))?;
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(|err| PoolError::Launch(format!("reading response: {err}")))?
            .to_bytes();
        Ok(HttpReply { status, body })
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| PoolError::Launch(format!("no response within {timeout:?}")))?
}

/// Writes `name` in `dir` via a synced temp file and rename, then syncs the directory.
fn write_durably(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), PoolError> {
    use std::io::Write;
    let fail = |err: std::io::Error| PoolError::Launch(format!("writing {name}: {err}"));
    let temp = dir.join(format!(".{name}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp).map_err(fail)?;
    file.write_all(bytes).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    std::fs::rename(&temp, dir.join(name)).map_err(fail)?;
    std::fs::File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(fail)
}

fn free_port() -> Result<u16, PoolError> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(|err| PoolError::Launch(format!("finding a free port: {err}")))
}

/// Starts, reconnects and tracks bindings for `opencode serve` hosts.
pub struct OpenCodeLauncher {
    config: OpenCodeConfig,
    backend: Arc<dyn ServeBackend>,
    client: HttpClient,
}

impl OpenCodeLauncher {
    fn host(&self, base: String, dir: PathBuf, password: &str) -> Result<OpenCodeHost, PoolError> {
        Ok(OpenCodeHost {
            base,
            authorization: authorization(password)?,
            dir,
            pid: HostPid {
                pid: 0,
                start_identity: String::new(),
            },
            client: self.client.clone(),
            timeout: self.config.request_timeout,
        })
    }

    async fn identify(&self, host: &mut OpenCodeHost) -> Result<(), PoolError> {
        let pid = host.info_pid().await?;
        host.pid = self
            .backend
            .identify(pid)
            .ok_or_else(|| PoolError::Launch(format!("host pid {pid} is not running")))?;
        Ok(())
    }

    /// Waits for the new host to answer `/api/info`, backing off between connection attempts.
    async fn await_ready(&self, host: &mut OpenCodeHost) -> Result<(), PoolError> {
        let deadline = Instant::now() + self.config.startup_timeout;
        let mut backoff = Duration::from_millis(25);
        loop {
            match self.identify(host).await {
                Ok(()) => return Ok(()),
                Err(err) if Instant::now() >= deadline => {
                    return Err(PoolError::Launch(format!(
                        "opencode serve not ready within {:?}: {err}",
                        self.config.startup_timeout
                    )));
                }
                Err(_) => {
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_millis(500));
                }
            }
        }
    }
}

impl HostLauncher for OpenCodeLauncher {
    type Handle = Arc<OpenCodeHost>;

    fn start<'a>(
        &'a self,
        _account_key: &'a str,
        instance_id: &'a str,
    ) -> Io<'a, Result<StartedHost<Arc<OpenCodeHost>>, PoolError>> {
        Box::pin(async move {
            let dir = self.config.state_dir.join(instance_id);
            std::fs::create_dir_all(&dir)
                .map_err(|err| launch_io_error(format!("creating {dir:?}"), &err))?;
            let password = hex::encode(rand::random::<[u8; 32]>());
            write_durably(&dir, PASSWORD_FILE, password.as_bytes())?;
            let port = free_port()?;
            let base = format!("http://127.0.0.1:{port}");
            let mut host = self.host(base.clone(), dir.clone(), &password)?;
            let started = async {
                self.backend
                    .start(&dir, port, &password, &self.config.env)
                    .await?;
                self.await_ready(&mut host).await
            };
            if let Err(err) = started.await {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(err);
            }
            Ok(StartedHost {
                handle: Arc::new(host),
                control_channel_uri: format!("{base}#{instance_id}"),
            })
        })
    }

    fn connect<'a>(
        &'a self,
        control_channel_uri: &'a str,
    ) -> Io<'a, Result<Arc<OpenCodeHost>, PoolError>> {
        Box::pin(async move {
            let (base, instance_id) = parse_host_uri(control_channel_uri).ok_or_else(|| {
                PoolError::Launch(format!("not an opencode host uri: {control_channel_uri}"))
            })?;
            let dir = self.config.state_dir.join(&instance_id);
            let password = std::fs::read_to_string(dir.join(PASSWORD_FILE)).map_err(|err| {
                PoolError::Launch(format!("no host instance {instance_id}: {err}"))
            })?;
            let mut host = self.host(base, dir, password.trim())?;
            self.identify(&mut host).await?;
            Ok(Arc::new(host))
        })
    }

    fn is_alive(&self, handle: &Arc<OpenCodeHost>) -> bool {
        self.backend.is_alive(&handle.pid)
    }

    fn stop<'a>(&'a self, handle: &'a Arc<OpenCodeHost>) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            if self.backend.is_alive(&handle.pid) {
                self.backend.stop(&handle.pid).await?;
            }
            match std::fs::remove_dir_all(&handle.dir) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    Err(PoolError::Launch(format!("removing host directory: {err}")))
                }
                _ => Ok(()),
            }
        })
    }

    fn write_binding<'a>(
        &'a self,
        handle: &'a Arc<OpenCodeHost>,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let stored = StoredBinding::from(binding);
            let mut held = handle.read_bindings()?;
            if held.contains(&stored) {
                return Ok(());
            }
            held.retain(|held| held.session_bind_token != stored.session_bind_token);
            held.push(stored);
            handle.write_bindings(&held)
        })
    }

    fn bindings<'a>(
        &'a self,
        handle: &'a Arc<OpenCodeHost>,
    ) -> Io<'a, Result<Vec<HostBinding>, PoolError>> {
        Box::pin(async move {
            let mut out = Vec::new();
            for stored in handle.read_bindings()? {
                let binding = SessionBinding::from(stored);
                let path = format!(
                    "/api/session?limit=50&search={}",
                    binding.session_bind_token.replace(':', "%3A")
                );
                let found = handle
                    .call(Method::GET, &path, None)
                    .await?
                    .ok("search sessions")?;
                let external_session_id = found["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|session| tag_matches(session, &binding))
                    .and_then(|session| session["id"].as_str().map(str::to_owned));
                out.push(HostBinding {
                    binding,
                    external_session_id,
                });
            }
            Ok(out)
        })
    }

    fn remove_binding<'a>(
        &'a self,
        handle: &'a Arc<OpenCodeHost>,
        session_bind_token: &'a str,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let mut held = handle.read_bindings()?;
            held.retain(|held| held.session_bind_token != session_bind_token);
            handle.write_bindings(&held)
        })
    }
}

/// Incremental SSE decoder yielding each event's joined `data:` payload.
#[derive(Default)]
struct SseDecoder {
    buffer: Vec<u8>,
    data: Vec<String>,
}

impl SseDecoder {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(self.data.join("\n"));
                    self.data.clear();
                }
                continue;
            }
            let line = String::from_utf8_lossy(&line);
            if let Some(rest) = line.strip_prefix("data") {
                let rest = rest.strip_prefix(':').unwrap_or(rest);
                self.data
                    .push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
            }
        }
        events
    }
}

struct ActiveTurn {
    attempt: TurnAttempt,
    message_id: String,
    /// Set once `session.inbox.delivered` names `message_id`; events before that are not this turn's.
    delivered: bool,
    /// Model calls (`session.step.ended`) reported so far.
    steps: u32,
}

#[derive(Default)]
struct TurnState {
    active: Option<ActiveTurn>,
    accepted: VecDeque<(String, TurnAccepted)>,
    tool_names: BTreeMap<String, String>,
    cumulative_input_tokens: u64,
}

struct SessionSlot {
    agent_id: String,
    /// The binding's own identity; every usage sample carries it, never the live session's.
    identity: SampleSession,
    /// The launch's `provider/model`; empty when reattached without a launch spec.
    model: String,
    account_key: String,
    binding: SessionBinding,
    host: Arc<HostInstance<Arc<OpenCodeHost>>>,
    started: Instant,
    turn: Mutex<TurnState>,
    /// Serialises delivery and cancellation so a cancel never slips in before an acceptance.
    delivering: tokio::sync::Mutex<()>,
}

/// What one host event means for the session it names.
enum Effect {
    Text(TurnAttempt, String),
    Tool(TurnAttempt, ToolCallEvent),
    Usage(UsageSample),
    Settled(TurnAttempt, TurnOutcome),
}

impl SessionSlot {
    /// Folds one event in; returns what to report, attributing only to the delivered attempt.
    fn apply(&self, kind: &str, data: &Value) -> Option<Effect> {
        let mut turn = self.turn.lock();
        if kind == "session.inbox.delivered" {
            if let Some(active) = turn.active.as_mut()
                && data["inboxID"] == active.message_id.as_str()
            {
                active.delivered = true;
            }
            return None;
        }
        let active = turn.active.as_mut().filter(|active| active.delivered)?;
        let attempt = active.attempt.clone();
        if kind == "session.step.ended" {
            active.steps += 1;
        }
        let step = active.steps;
        match kind {
            "session.text.delta" => {
                let delta = data["delta"].as_str().filter(|delta| !delta.is_empty())?;
                Some(Effect::Text(attempt, delta.to_owned()))
            }
            "session.tool.input.started" => {
                let (id, name) = (data["id"].as_str()?, data["name"].as_str()?);
                turn.tool_names.insert(id.to_owned(), name.to_owned());
                None
            }
            "session.tool.called" => {
                let id = data["id"].as_str()?.to_owned();
                let name = turn.tool_names.remove(&id)?;
                Some(Effect::Tool(
                    attempt,
                    ToolCallEvent {
                        id,
                        name,
                        arguments_json: data["input"].to_string(),
                    },
                ))
            }
            "session.step.ended" => {
                let tokens = &data["tokens"];
                let count = |value: &Value| value.as_f64().unwrap_or(0.0) as u64;
                let call = CallUsage {
                    call_key: format!("{}#{step}", attempt.intent_key),
                    model_key: self.model.clone(),
                    uncached_input_tokens: count(&tokens["input"]),
                    cached_read_tokens: count(&tokens["cache"]["read"]),
                    // opencode reports one cache-write count without a TTL; 5m is the provider default.
                    cache_write_5m_tokens: count(&tokens["cache"]["write"]),
                    output_tokens: count(&tokens["output"]),
                    reasoning_tokens: count(&tokens["reasoning"]),
                    // opencode reports 0 for an unpriced model, so only a positive cost is a price.
                    cost_micros: data["cost"]
                        .as_f64()
                        .filter(|cost| *cost > 0.0)
                        .map(|cost| (cost * 1_000_000.0).round() as u64),
                    ..CallUsage::default()
                };
                let input = call.uncached_input_tokens
                    + call.cached_read_tokens
                    + call.cache_write_5m_tokens;
                turn.cumulative_input_tokens += input;
                Some(Effect::Usage(UsageSample {
                    context_tokens: input + call.output_tokens,
                    cumulative_input_tokens: turn.cumulative_input_tokens,
                    elapsed: self.started.elapsed(),
                    session: Some(self.identity.clone()),
                    call: Some(call),
                }))
            }
            "session.execution.succeeded" => self.settle(&mut turn, TurnOutcome::Completed),
            "session.execution.interrupted" => self.settle(&mut turn, TurnOutcome::Cancelled),
            "session.execution.failed" => {
                let error = &data["error"];
                let message = error["message"]
                    .as_str()
                    .map_or_else(|| error.to_string(), str::to_owned);
                self.settle(&mut turn, TurnOutcome::Failed(message))
            }
            _ => None,
        }
    }

    fn settle(&self, turn: &mut TurnState, outcome: TurnOutcome) -> Option<Effect> {
        turn.tool_names.clear();
        turn.active
            .take()
            .map(|active| Effect::Settled(active.attempt, outcome))
    }

    /// Settles the active attempt regardless of delivery, for cancels and lost streams.
    fn settle_now(&self, outcome: TurnOutcome) -> Option<Effect> {
        self.settle(&mut self.turn.lock(), outcome)
    }

    fn accepted(&self, intent_key: &str) -> Option<TurnAccepted> {
        self.turn
            .lock()
            .accepted
            .iter()
            .find(|(key, _)| key == intent_key)
            .map(|(_, accepted)| accepted.clone())
    }

    fn remember(&self, intent_key: &str, accepted: &TurnAccepted) {
        let mut turn = self.turn.lock();
        turn.accepted
            .push_back((intent_key.to_owned(), accepted.clone()));
        if turn.accepted.len() > ACCEPTED_INTENTS_KEPT {
            turn.accepted.pop_front();
        }
    }
}

#[derive(Default)]
struct Shared {
    sessions: Mutex<BTreeMap<String, Arc<SessionSlot>>>,
    observer: Option<Arc<dyn TurnObserver>>,
}

impl Shared {
    async fn report(&self, agent_id: &str, effect: Effect) {
        let Some(observer) = &self.observer else {
            return;
        };
        match effect {
            Effect::Text(attempt, delta) => observer.on_text(agent_id, &attempt, &delta).await,
            Effect::Tool(attempt, call) => observer.on_tool_call(agent_id, &attempt, call).await,
            Effect::Usage(sample) => observer.on_usage(agent_id, sample).await,
            Effect::Settled(attempt, outcome) => {
                observer.on_turn_settled(agent_id, &attempt, outcome).await;
            }
        }
    }

    async fn dispatch(&self, payload: &str) {
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        let (Some(kind), Some(session_id)) =
            (event["type"].as_str(), event["data"]["sessionID"].as_str())
        else {
            return;
        };
        let Some(slot) = self.sessions.lock().get(session_id).cloned() else {
            return;
        };
        if let Some(effect) = slot.apply(kind, &event["data"]) {
            self.report(&slot.agent_id, effect).await;
        }
    }

    /// Fails every in-flight turn on `uri`: events lost with the stream can no longer be attributed.
    async fn stream_lost(&self, uri: &str) {
        let slots: Vec<_> = self
            .sessions
            .lock()
            .values()
            .filter(|slot| slot.host.control_channel_uri == uri)
            .cloned()
            .collect();
        for slot in slots {
            let lost = TurnOutcome::Failed("opencode event stream ended".into());
            if let Some(effect) = slot.settle_now(lost) {
                self.report(&slot.agent_id, effect).await;
            }
        }
    }
}

pub struct OpenCodeServe {
    supervisor: SharedHostSupervisor<OpenCodeLauncher>,
    shared: Arc<Shared>,
    streams: Mutex<BTreeMap<String, AbortHandle>>,
    /// Serialises stream setup so one host never gets two event streams.
    stream_setup: tokio::sync::Mutex<()>,
}

impl OpenCodeServe {
    pub fn new(host: Arc<dyn ProcessHost>, config: OpenCodeConfig) -> Self {
        let backend = Arc::new(ProcessServe::new(config.binary.clone(), host));
        Self::with_backend(config, backend)
    }

    /// An adapter whose host processes come from `backend`; everything above the OS process is real.
    pub fn with_backend(config: OpenCodeConfig, backend: Arc<dyn ServeBackend>) -> Self {
        Self {
            supervisor: SharedHostSupervisor::new(OpenCodeLauncher {
                config,
                backend,
                client: new_client(),
            }),
            shared: Arc::new(Shared::default()),
            streams: Mutex::new(BTreeMap::new()),
            stream_setup: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        Arc::get_mut(&mut self.shared)
            .expect("observer is attached before the adapter is shared")
            .observer = Some(observer);
        self
    }

    pub fn observer(&self) -> Option<&Arc<dyn TurnObserver>> {
        self.shared.observer.as_ref()
    }

    pub fn supervisor(&self) -> &SharedHostSupervisor<OpenCodeLauncher> {
        &self.supervisor
    }

    fn slot(&self, external_session_id: &str) -> Result<Arc<SessionSlot>, PoolError> {
        self.shared
            .sessions
            .lock()
            .get(external_session_id)
            .cloned()
            .ok_or_else(|| {
                PoolError::TurnRejected(format!(
                    "opencode session {external_session_id} is not attached"
                ))
            })
    }

    /// The account's current host, refusing a binding prepared for any other host.
    async fn bound_host(
        &self,
        key: &SessionKey,
        binding: &SessionBinding,
    ) -> Result<Arc<HostInstance<Arc<OpenCodeHost>>>, PoolError> {
        self.supervisor
            .reserve_binding(&key.account_key, binding)
            .await?;
        let instance = self.supervisor.ensure(&key.account_key).await?;
        if binding.control_channel_uri.as_deref() != Some(&instance.control_channel_uri) {
            return Err(PoolError::BindingMismatch(
                "host was replaced during launch".into(),
            ));
        }
        Ok(instance)
    }

    /// Subscribes to the host's event stream before any prompt, so no turn event can precede it.
    async fn ensure_stream(
        &self,
        instance: &Arc<HostInstance<Arc<OpenCodeHost>>>,
    ) -> Result<(), PoolError> {
        let _setup = self.stream_setup.lock().await;
        let uri = instance.control_channel_uri.clone();
        if self
            .streams
            .lock()
            .get(&uri)
            .is_some_and(|stream| !stream.is_finished())
        {
            return Ok(());
        }
        let host = &instance.handle;
        let request = host
            .request_builder(Method::GET, "/api/event")
            .header(ACCEPT, "text/event-stream")
            .body(Full::new(Bytes::new()))
            .map_err(|err| PoolError::Launch(format!("building request: {err}")))?;
        let response = tokio::time::timeout(host.timeout, host.client.request(request))
            .await
            .map_err(|_| PoolError::Launch("event stream did not open".into()))?
            .map_err(|err| PoolError::Launch(format!("event stream: {err}")))?;
        if response.status() != StatusCode::OK {
            return Err(PoolError::Launch(format!(
                "event stream: HTTP {}",
                response.status()
            )));
        }
        let shared = self.shared.clone();
        let task = tokio::spawn(pump_events(shared, uri.clone(), response));
        self.streams.lock().insert(uri, task.abort_handle());
        Ok(())
    }

    fn register(
        &self,
        key: &SessionKey,
        binding: &SessionBinding,
        model: Option<&str>,
        instance: Arc<HostInstance<Arc<OpenCodeHost>>>,
        external_session_id: &str,
    ) -> SessionLaunch {
        let slot = Arc::new(SessionSlot {
            agent_id: key.agent_id.clone(),
            identity: key.sample_session(binding.session_gen),
            model: model.unwrap_or_default().to_owned(),
            account_key: key.account_key.clone(),
            binding: binding.clone(),
            host: instance,
            started: Instant::now(),
            turn: Mutex::new(TurnState::default()),
            delivering: tokio::sync::Mutex::new(()),
        });
        self.shared
            .sessions
            .lock()
            .insert(external_session_id.to_owned(), slot);
        SessionLaunch {
            pid: None,
            start_identity: None,
            external_session_id: external_session_id.to_owned(),
            control_channel_uri: binding.control_channel_uri.clone(),
            session_bind_token: binding.session_bind_token.clone(),
            process_group_token: None,
        }
    }

    async fn host_for(
        &self,
        launch: &SessionLaunch,
    ) -> Result<(Arc<SessionSlot>, Arc<OpenCodeHost>), PoolError> {
        let slot = self.slot(&launch.external_session_id)?;
        if launch.control_channel_uri.as_deref() != Some(&slot.host.control_channel_uri) {
            return Err(PoolError::BindingMismatch(
                "launch names another host".into(),
            ));
        }
        let host = slot.host.handle.clone();
        Ok((slot, host))
    }
}

impl Drop for OpenCodeServe {
    fn drop(&mut self) {
        for stream in self.streams.lock().values() {
            stream.abort();
        }
    }
}

async fn pump_events(shared: Arc<Shared>, uri: String, mut response: http::Response<Incoming>) {
    let mut sse = SseDecoder::default();
    while let Some(Ok(frame)) = response.body_mut().frame().await {
        let Ok(data) = frame.into_data() else {
            continue;
        };
        for payload in sse.push(&data) {
            shared.dispatch(&payload).await;
        }
    }
    shared.stream_lost(&uri).await;
}

fn launch_directory(spec: &LaunchSpec) -> Result<String, PoolError> {
    if !spec.cwd.is_absolute() || !spec.cwd.is_dir() {
        return Err(PoolError::LaunchRefused(format!(
            "opencode session directory {:?} must be an existing absolute directory",
            spec.cwd
        )));
    }
    spec.cwd
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| PoolError::LaunchRefused("session directory is not UTF-8".into()))
}

fn model_ref(spec: &LaunchSpec) -> Result<Option<Value>, PoolError> {
    let Some(model) = spec.model.as_deref() else {
        return Ok(None);
    };
    let (provider, id) = model
        .split_once('/')
        .filter(|(provider, id)| !provider.is_empty() && !id.is_empty())
        .ok_or_else(|| {
            PoolError::LaunchRefused(format!("opencode model {model:?} must be provider/model"))
        })?;
    Ok(Some(json!({ "providerID": provider, "id": id })))
}

/// The committed transcript a replacement session never saw, as a preamble to the turn text.
fn replay_preamble(replay: &HandoffReplay) -> String {
    let mut text = format!(
        "[Earlier conversation (transcript {}..={}) you have not seen]\n",
        replay.covered_from, replay.covered_to
    );
    if let Some(summary) = &replay.summary {
        text.push_str(&format!("Summary: {summary}\n"));
    }
    for message in &replay.messages {
        text.push_str(&format!("[{}] {}\n", message.role, message.text));
    }
    text.push_str("[End of earlier conversation]\n\n");
    text
}

impl Observed for OpenCodeServe {
    fn with_observer(self, observer: Arc<dyn TurnObserver>) -> Self {
        OpenCodeServe::with_observer(self, observer)
    }
}

impl RuntimeAdapter for OpenCodeServe {
    fn adapter_key(&self) -> &'static str {
        "opencode"
    }

    fn runtime_class(&self) -> RuntimeClass {
        RuntimeClass::Multiplexed
    }

    /// Ensures the account's reconnectable host; its URI is persisted before any session RPC.
    fn prepare<'a>(
        &'a self,
        key: &'a SessionKey,
        _spec: &'a LaunchSpec,
    ) -> Io<'a, Result<Prepared, PoolError>> {
        Box::pin(async move {
            let instance = self.supervisor.ensure(&key.account_key).await?;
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
            let directory = launch_directory(spec)?;
            let model = model_ref(spec)?;
            let instance = self.bound_host(key, binding).await?;
            self.ensure_stream(&instance).await?;
            let mut body = json!({
                "id": session_id_for(binding),
                "title": session_title(&key.agent_id, binding),
                "metadata": { "akort": akort_tag(&key.agent_id, binding) },
                "location": { "directory": directory },
            });
            if let Some(model) = model {
                body["model"] = model;
            }
            let created = instance
                .handle
                .call(Method::POST, "/api/session", Some(&body))
                .await?
                .launch_ok("create session")?;
            let session = &created["data"];
            if !tag_matches(session, binding) {
                return Err(PoolError::BindingMismatch(
                    "host returned a session not tagged with this binding".into(),
                ));
            }
            let external_session_id = session["id"]
                .as_str()
                .ok_or_else(|| PoolError::Launch("created session has no id".into()))?;
            let launch = self.register(
                key,
                binding,
                spec.model.as_deref(),
                instance,
                external_session_id,
            );
            binding.check(RuntimeClass::Multiplexed, &launch)?;
            Ok(launch)
        })
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        external_session_id: &'a str,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            let directory = launch_directory(spec)?;
            let instance = self.bound_host(key, binding).await?;
            self.ensure_stream(&instance).await?;
            let host = &instance.handle;
            let mut session = host.session(external_session_id).await?.ok_or_else(|| {
                PoolError::LaunchRefused(format!("host has no session {external_session_id}"))
            })?;
            if session["location"]["directory"] != directory.as_str() {
                return Err(PoolError::LaunchRefused(format!(
                    "session {external_session_id} lives in {} not {directory}",
                    session["location"]["directory"]
                )));
            }
            let mut metadata = match session["metadata"].take() {
                Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            metadata.insert("akort".into(), akort_tag(&key.agent_id, binding));
            let patch = json!({
                "title": session_title(&key.agent_id, binding),
                "metadata": metadata,
            });
            host.call(
                Method::PATCH,
                &format!("/api/session/{external_session_id}"),
                Some(&patch),
            )
            .await?
            .launch_ok("tag session")?;
            let launch = self.register(
                key,
                binding,
                spec.model.as_deref(),
                instance,
                external_session_id,
            );
            binding.check(RuntimeClass::Multiplexed, &launch)?;
            Ok(launch)
        })
    }

    fn reattach<'a>(
        &'a self,
        key: &'a SessionKey,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async move {
            let target = self.supervisor.reattach(&key.account_key, binding).await?;
            self.ensure_stream(&target.instance)
                .await
                .map_err(|_| ReattachRefused::Mismatch)?;
            let launch = self.register(
                key,
                binding,
                None,
                target.instance,
                &target.external_session_id,
            );
            Ok(Reattached {
                launch,
                session_gen: binding.session_gen,
            })
        })
    }

    /// Unbinds the session and interrupts its turn; the shared host keeps running.
    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async move {
            let Some(slot) = self
                .shared
                .sessions
                .lock()
                .remove(&launch.external_session_id)
            else {
                return Ok(TerminateOutcome::NotRunning);
            };
            if let Some(effect) = slot.settle_now(TurnOutcome::Cancelled) {
                let path = format!("/api/session/{}/interrupt", launch.external_session_id);
                if let Err(err) = slot.host.handle.call(Method::POST, &path, None).await {
                    tracing::warn!(%err, "could not interrupt a terminated opencode session");
                }
                self.shared.report(&slot.agent_id, effect).await;
            }
            self.supervisor
                .unbind(&slot.account_key, &slot.binding)
                .await?;
            Ok(TerminateOutcome::NotRunning)
        })
    }

    fn deliver_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        turn: &'a TurnRequest,
    ) -> Io<'a, Result<TurnAccepted, PoolError>> {
        Box::pin(async move {
            let (slot, host) = self.host_for(launch).await?;
            let _delivering = slot.delivering.lock().await;
            let intent_key = &turn.attempt.intent_key;
            if let Some(accepted) = slot.accepted(intent_key) {
                return Ok(accepted);
            }
            let session_id = &launch.external_session_id;
            let message_id = message_id_for(session_id, intent_key);
            let accepted = TurnAccepted {
                runtime_ack_id: message_id.clone(),
            };
            if host.holds_message(session_id, &message_id).await? {
                slot.remember(intent_key, &accepted);
                return Ok(accepted);
            }
            {
                let mut state = slot.turn.lock();
                if let Some(active) = &state.active {
                    return Err(PoolError::Launch(format!(
                        "session busy: turn {} is still running",
                        active.attempt.turn_id
                    )));
                }
                state.active = Some(ActiveTurn {
                    attempt: turn.attempt.clone(),
                    message_id: message_id.clone(),
                    delivered: false,
                    steps: 0,
                });
            }
            let delivered = async {
                self.ensure_stream(&slot.host).await?;
                let text = match &turn.replay {
                    Some(replay) => format!("{}{}", replay_preamble(replay), turn.text),
                    None => turn.text.clone(),
                };
                let body = json!({
                    "id": message_id,
                    "text": text,
                    "metadata": { "akort": {
                        "intent_key": intent_key,
                        "turn_id": turn.attempt.turn_id,
                        "turn_generation": turn.attempt.turn_generation,
                    }},
                });
                host.call(
                    Method::POST,
                    &format!("/api/session/{session_id}/prompt"),
                    Some(&body),
                )
                .await?
                .turn_ok("prompt")
            };
            if let Err(err) = delivered.await {
                let mut state = slot.turn.lock();
                if state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.attempt == turn.attempt)
                {
                    state.active = None;
                }
                return Err(err);
            }
            slot.remember(intent_key, &accepted);
            Ok(accepted)
        })
    }

    fn reconcile_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        intent_key: &'a str,
    ) -> Io<'a, TurnReconcile> {
        Box::pin(async move {
            let (slot, host) = match self.host_for(launch).await {
                Ok(found) => found,
                Err(err) => return TurnReconcile::Unknown(err.to_string()),
            };
            if let Some(accepted) = slot.accepted(intent_key) {
                return TurnReconcile::Accepted(accepted);
            }
            let message_id = message_id_for(&launch.external_session_id, intent_key);
            match host
                .holds_message(&launch.external_session_id, &message_id)
                .await
            {
                Ok(true) => TurnReconcile::Accepted(TurnAccepted {
                    runtime_ack_id: message_id,
                }),
                Ok(false) => TurnReconcile::NotExecuted,
                Err(err) => TurnReconcile::Unknown(err.to_string()),
            }
        })
    }

    /// Drops the prompt if still queued, else interrupts; `session.execution.interrupted` then settles it.
    fn cancel_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        attempt: &'a TurnAttempt,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let (slot, host) = self.host_for(launch).await?;
            let _delivering = slot.delivering.lock().await;
            let Some((message_id, delivered)) = slot
                .turn
                .lock()
                .active
                .as_ref()
                .filter(|active| active.attempt == *attempt)
                .map(|active| (active.message_id.clone(), active.delivered))
            else {
                return Ok(());
            };
            let session_id = &launch.external_session_id;
            if !delivered {
                let dropped = host
                    .call(
                        Method::DELETE,
                        &format!("/api/session/{session_id}/inbox/{message_id}"),
                        None,
                    )
                    .await?;
                if dropped.status.is_success() {
                    if let Some(effect) = slot.settle_now(TurnOutcome::Cancelled) {
                        self.shared.report(&slot.agent_id, effect).await;
                    }
                    return Ok(());
                }
            }
            host.call(
                Method::POST,
                &format!("/api/session/{session_id}/interrupt"),
                None,
            )
            .await?
            .turn_ok("interrupt")?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_uri_round_trips_and_rejects_foreign_shapes() {
        assert_eq!(
            parse_host_uri("http://127.0.0.1:4096#0190-ab"),
            Some(("http://127.0.0.1:4096".into(), "0190-ab".into()))
        );
        for bad in [
            "http://127.0.0.1:4096",
            "http://127.0.0.1:4096#",
            "http://example.com:4096#x",
            "https://127.0.0.1:4096#x",
            "http://127.0.0.1:4096#../etc",
            "uds:///run/x.sock#x",
        ] {
            assert_eq!(parse_host_uri(bad), None, "{bad}");
        }
    }

    #[test]
    fn ids_are_deterministic_prefixed_and_distinct() {
        let a = SessionBinding {
            resume_attempt_id: "a".into(),
            session_gen: 1,
            session_bind_token: "bind:1".into(),
            control_channel_uri: None,
        };
        let b = SessionBinding {
            session_bind_token: "bind:2".into(),
            ..a.clone()
        };
        assert_eq!(session_id_for(&a), session_id_for(&a.clone()));
        assert_ne!(session_id_for(&a), session_id_for(&b));
        assert!(session_id_for(&a).starts_with("ses_"));
        let m = message_id_for("ses_1", "intent");
        assert!(m.starts_with("msg_"));
        assert_eq!(m, message_id_for("ses_1", "intent"));
        assert_ne!(m, message_id_for("ses_2", "intent"));
    }

    #[tokio::test]
    async fn a_missing_binary_refuses_the_launch_permanently() {
        let state_dir =
            std::env::temp_dir().join(format!("akort-opencode-{}", uuid::Uuid::now_v7()));
        let adapter = OpenCodeServe::new(
            Arc::new(ProcfsHost),
            OpenCodeConfig {
                binary: state_dir.join("no-such-opencode"),
                state_dir: state_dir.clone(),
                ..OpenCodeConfig::default()
            },
        );
        let key = SessionKey {
            agent_id: "agent".into(),
            harness_key: "opencode".into(),
            provider_key: "opencode".into(),
            account_key: "acct".into(),
        };
        let refused = adapter.prepare(&key, &LaunchSpec::default()).await;
        let _ = std::fs::remove_dir_all(&state_dir);
        assert!(
            matches!(&refused, Err(PoolError::LaunchRefused(message)) if message.contains("spawning")),
            "{refused:?}"
        );
    }

    #[test]
    fn launch_io_errors_split_refusals_from_transient_failures() {
        use std::io::{Error, ErrorKind};
        for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied] {
            assert!(matches!(
                launch_io_error("x".into(), &Error::from(kind)),
                PoolError::LaunchRefused(_)
            ));
        }
        assert!(matches!(
            launch_io_error("x".into(), &Error::from(ErrorKind::Interrupted)),
            PoolError::Launch(_)
        ));
    }

    #[test]
    fn rpc_client_errors_refuse_but_server_and_throttle_errors_stay_transient() {
        let reply = |status| HttpReply {
            status,
            body: Bytes::from_static(b"{}"),
        };
        assert!(matches!(
            reply(StatusCode::BAD_REQUEST).launch_ok("create"),
            Err(PoolError::LaunchRefused(_))
        ));
        assert!(matches!(
            reply(StatusCode::BAD_GATEWAY).launch_ok("create"),
            Err(PoolError::Launch(_))
        ));
        assert!(matches!(
            reply(StatusCode::BAD_REQUEST).turn_ok("prompt"),
            Err(PoolError::TurnRejected(_))
        ));
        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::REQUEST_TIMEOUT,
        ] {
            assert!(matches!(
                reply(status).turn_ok("prompt"),
                Err(PoolError::Launch(_))
            ));
        }
    }

    #[test]
    fn sse_decoder_handles_split_chunks_and_comments() {
        let mut sse = SseDecoder::default();
        assert!(sse.push(b"data: {\"a\"").is_empty());
        assert_eq!(sse.push(b":1}\r\n\r\n: heartbeat\n\n"), vec!["{\"a\":1}"]);
    }

    fn slot_with_active(message_id: &str) -> SessionSlot {
        let host = Arc::new(HostInstance {
            control_channel_uri: "http://127.0.0.1:1#x".into(),
            handle: Arc::new(OpenCodeHost {
                base: "http://127.0.0.1:1".into(),
                authorization: HeaderValue::from_static("Basic x"),
                dir: PathBuf::new(),
                pid: HostPid {
                    pid: 0,
                    start_identity: String::new(),
                },
                client: new_client(),
                timeout: Duration::from_secs(1),
            }),
        });
        SessionSlot {
            agent_id: "agent".into(),
            identity: SampleSession::default(),
            model: String::new(),
            account_key: "acct".into(),
            binding: SessionBinding {
                resume_attempt_id: "a".into(),
                session_gen: 1,
                session_bind_token: "bind:1".into(),
                control_channel_uri: None,
            },
            host,
            started: Instant::now(),
            turn: Mutex::new(TurnState {
                active: Some(ActiveTurn {
                    attempt: TurnAttempt {
                        intent_key: "i".into(),
                        turn_id: "t".into(),
                        turn_generation: 1,
                    },
                    message_id: message_id.into(),
                    delivered: false,
                    steps: 0,
                }),
                ..TurnState::default()
            }),
            delivering: tokio::sync::Mutex::new(()),
        }
    }

    #[test]
    fn events_before_our_message_is_delivered_are_not_attributed() {
        let slot = slot_with_active("msg_ours");
        let text = json!({ "delta": "x" });
        assert!(slot.apply("session.text.delta", &text).is_none());
        assert!(
            slot.apply("session.execution.succeeded", &json!({}))
                .is_none()
        );
        slot.apply(
            "session.inbox.delivered",
            &json!({ "inboxID": "msg_other" }),
        );
        assert!(slot.apply("session.text.delta", &text).is_none());
        slot.apply("session.inbox.delivered", &json!({ "inboxID": "msg_ours" }));
        assert!(matches!(
            slot.apply("session.text.delta", &text),
            Some(Effect::Text(_, delta)) if delta == "x"
        ));
        slot.apply(
            "session.tool.input.started",
            &json!({ "id": "c1", "name": "read" }),
        );
        assert!(matches!(
            slot.apply("session.tool.called", &json!({ "id": "c1", "input": { "p": 1 } })),
            Some(Effect::Tool(_, call)) if call.name == "read" && call.arguments_json == r#"{"p":1}"#
        ));
        assert!(matches!(
            slot.apply("session.execution.failed", &json!({ "error": { "message": "boom" } })),
            Some(Effect::Settled(_, TurnOutcome::Failed(message))) if message == "boom"
        ));
        assert!(
            slot.apply("session.execution.succeeded", &json!({}))
                .is_none()
        );
    }
}
