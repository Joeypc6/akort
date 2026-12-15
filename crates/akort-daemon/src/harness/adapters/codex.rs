//! `codex app-server`: one detached host per account, driven over its WebSocket-over-UDS control socket.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::Observed;
use super::replay::render_replay;
use super::shared_host::{
    HostBinding, HostInstance, HostLauncher, SharedHostSupervisor, StartedHost,
};
use crate::Io;
use crate::harness::pool::{
    LaunchSpec, PoolError, Prepared, ReattachRefused, Reattached, RuntimeAdapter, RuntimeClass,
    SessionBinding, SessionKey, SessionLaunch, TerminateOutcome, ToolCallEvent, TurnAccepted,
    TurnAttempt, TurnObserver, TurnOutcome, TurnReconcile, TurnRequest, in_process_launch,
    terminate_verified,
};
use crate::mcp::advisories::{CallUsage, CommandSample, SampleSession, UsageSample};
use crate::process::{Liveness, ProcessHost, ProcfsHost};

const SOCKET_FILE: &str = "app.sock";
const HOST_FILE: &str = "host.json";
const LOG_FILE: &str = "app-server.log";
const BINDINGS_DIR: &str = "bindings";
/// `sockaddr_un.sun_path` holds 108 bytes including the NUL.
const SUN_PATH_MAX: usize = 107;
/// Events for turns this daemon never claimed (e.g. started before a restart) are kept only this deep.
const ORPHAN_EVENTS_KEPT: usize = 512;
const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;

/// Launch settings for the shared `codex app-server` host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexConfig {
    pub binary: PathBuf,
    /// Per-instance directories (control socket, binding records, log) live here and must outlive akortd.
    pub state_dir: PathBuf,
    /// Extra environment for the host, e.g. `CODEX_HOME` to isolate one account's codex state.
    pub env: BTreeMap<String, String>,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
}

impl Default for CodexConfig {
    fn default() -> Self {
        let state_root = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")))
            .unwrap_or_else(std::env::temp_dir);
        Self {
            binary: PathBuf::from("codex"),
            state_dir: state_root.join("akort/codex"),
            env: BTreeMap::new(),
            startup_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(30),
        }
    }
}

fn socket_uri(path: &Path) -> String {
    format!("unix://{}", path.display())
}

/// The socket path of a `unix://` URI, in the form `codex app-server --listen` takes.
fn socket_path(uri: &str) -> Option<PathBuf> {
    uri.strip_prefix("unix://")
        .filter(|path| path.starts_with('/'))
        .map(PathBuf::from)
}

/// The `threadSource` a session is created with, so a fresh daemon can find it by bind token.
fn bind_tag(session_bind_token: &str) -> String {
    format!("akort:{session_bind_token}")
}

fn binding_file(session_bind_token: &str) -> String {
    let safe: String = session_bind_token
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.json")
}

fn str_at<'v>(value: &'v Value, pointer: &str) -> Option<&'v str> {
    value.pointer(pointer).and_then(Value::as_str)
}

fn u64_at(value: &Value, pointer: &str) -> u64 {
    value.pointer(pointer).and_then(Value::as_u64).unwrap_or(0)
}

/// Minimal RFC 6455 client framing: the codex control socket upgrades to WebSocket before JSON-RPC.
mod ws {
    use super::*;

    pub(super) const OP_CONTINUATION: u8 = 0x0;
    pub(super) const OP_TEXT: u8 = 0x1;
    pub(super) const OP_BINARY: u8 = 0x2;
    pub(super) const OP_CLOSE: u8 = 0x8;
    pub(super) const OP_PING: u8 = 0x9;
    pub(super) const OP_PONG: u8 = 0xA;

    pub(super) enum Message {
        Text(String),
        Ping(Vec<u8>),
        Close,
    }

    fn invalid(detail: impl Into<String>) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, detail.into())
    }

    /// Upgrades `stream`; returns the buffered read half positioned at the first frame.
    pub(super) async fn handshake(
        stream: UnixStream,
    ) -> std::io::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf)> {
        let (read, mut write) = stream.into_split();
        let key = base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 16]>());
        let request = format!(
            "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        write.write_all(request.as_bytes()).await?;
        let mut reader = BufReader::new(read);
        let mut status = String::new();
        reader.read_line(&mut status).await?;
        if !status.starts_with("HTTP/1.1 101") {
            return Err(invalid(format!("upgrade refused: {}", status.trim())));
        }
        let mut header_bytes = 0;
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).await?;
            header_bytes += read;
            if read == 0 || header_bytes > 16 * 1024 {
                return Err(invalid("truncated or oversized upgrade response"));
            }
            if line == "\r\n" {
                return Ok((reader, write));
            }
        }
    }

    /// One client frame; RFC 6455 requires client frames to be masked.
    pub(super) fn client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        match payload.len() {
            len @ 0..=125 => frame.push(0x80 | len as u8),
            len @ 126..=0xFFFF => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        let mask = rand::random::<[u8; 4]>();
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        frame
    }

    /// The next complete message, reassembling fragments and skipping pongs.
    pub(super) async fn read_message<R: AsyncBufRead + Unpin>(
        reader: &mut R,
    ) -> std::io::Result<Message> {
        let mut assembled: Option<Vec<u8>> = None;
        loop {
            let mut head = [0u8; 2];
            reader.read_exact(&mut head).await?;
            let fin = head[0] & 0x80 != 0;
            let opcode = head[0] & 0x0F;
            let masked = head[1] & 0x80 != 0;
            let len = match head[1] & 0x7F {
                126 => u64::from(reader.read_u16().await?),
                127 => reader.read_u64().await?,
                len => u64::from(len),
            };
            if len > MAX_FRAME_BYTES {
                return Err(invalid(format!("frame of {len} bytes")));
            }
            let mut mask = [0u8; 4];
            if masked {
                reader.read_exact(&mut mask).await?;
            }
            let mut payload = vec![0u8; len as usize];
            reader.read_exact(&mut payload).await?;
            if masked {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[i % 4];
                }
            }
            match opcode {
                OP_PING => return Ok(Message::Ping(payload)),
                OP_PONG => continue,
                OP_CLOSE => return Ok(Message::Close),
                OP_TEXT | OP_BINARY if assembled.is_none() => assembled = Some(payload),
                OP_CONTINUATION if assembled.is_some() => {
                    if let Some(buffer) = assembled.as_mut() {
                        buffer.extend_from_slice(&payload);
                    }
                }
                other => return Err(invalid(format!("unexpected opcode {other:#x}"))),
            }
            if fin && let Some(bytes) = assembled.take() {
                return String::from_utf8(bytes)
                    .map(Message::Text)
                    .map_err(|_| invalid("non-UTF-8 text frame"));
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RpcError {
    /// The request never left this daemon, so the host provably did not act on it.
    NotSent(String),
    /// The host answered with a JSON-RPC error `code`.
    Rejected(i64, String),
    /// The request was sent but its answer was lost; the host may have acted on it.
    Lost(String),
}

/// JSON-RPC "invalid request" / "invalid params": the same request can never succeed.
fn invalid_request(code: i64) -> bool {
    matches!(code, -32600 | -32602)
}

impl RpcError {
    fn into_pool(self, method: &str) -> PoolError {
        match self {
            Self::Rejected(code, detail) if method == "thread/resume" => {
                PoolError::ResumeUnsupported(format!("codex thread/resume ({code}): {detail}"))
            }
            Self::Rejected(code, detail)
                if matches!(method, "turn/start" | "turn/interrupt") && invalid_request(code) =>
            {
                PoolError::TurnRejected(format!("codex {method} ({code}): {detail}"))
            }
            Self::Rejected(code, detail) => {
                PoolError::Launch(format!("codex {method}: rejected ({code}): {detail}"))
            }
            Self::NotSent(detail) => {
                PoolError::Launch(format!("codex {method}: not sent: {detail}"))
            }
            Self::Lost(detail) => {
                PoolError::Launch(format!("codex {method}: outcome unknown: {detail}"))
            }
        }
    }
}

/// What a connection routes to the session that owns a thread, in arrival order.
enum Inbound {
    Event(Value),
    /// The daemon accepted `turn_id` for `attempt`; its earlier events were held until now.
    Claim(String, TurnAttempt),
    Closed(String),
}

#[derive(Default)]
struct ConnState {
    closed: Option<String>,
    pending: HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>,
    routes: HashMap<String, mpsc::UnboundedSender<Inbound>>,
}

/// One initialized JSON-RPC connection to a host; requests multiplex by id, notifications route by `threadId`.
struct Conn {
    outbound: mpsc::UnboundedSender<Vec<u8>>,
    state: Mutex<ConnState>,
    next_id: AtomicU64,
    timeout: Duration,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Conn {
    async fn open(socket: &Path, timeout: Duration) -> Result<Arc<Self>, String> {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(|error| format!("connect {}: {error}", socket.display()))?;
        let (reader, writer) = tokio::time::timeout(timeout, ws::handshake(stream))
            .await
            .map_err(|_| "websocket upgrade timed out".to_owned())?
            .map_err(|error| format!("websocket upgrade: {error}"))?;
        let (outbound, frames) = mpsc::unbounded_channel();
        let conn = Arc::new(Self {
            outbound,
            state: Mutex::new(ConnState::default()),
            next_id: AtomicU64::new(1),
            timeout,
            tasks: Mutex::new(Vec::new()),
        });
        let write = tokio::spawn(write_loop(writer, frames));
        let read = tokio::spawn(read_loop(Arc::downgrade(&conn), reader));
        conn.tasks.lock().extend([write, read]);
        let client_info = json!({
            "clientInfo": { "name": "akort", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": { "experimentalApi": false },
        });
        conn.request("initialize", client_info)
            .await
            .map_err(|error| format!("initialize: {error:?}"))?;
        conn.notify("initialized", Value::Null);
        Ok(conn)
    }

    fn is_open(&self) -> bool {
        self.state.lock().closed.is_none()
    }

    fn send(&self, message: &Value) -> bool {
        let frame = ws::client_frame(ws::OP_TEXT, message.to_string().as_bytes());
        self.outbound.send(frame).is_ok()
    }

    fn notify(&self, method: &str, params: Value) {
        let mut message = json!({ "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.send(&message);
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        {
            let mut state = self.state.lock();
            if let Some(reason) = &state.closed {
                return Err(RpcError::NotSent(reason.clone()));
            }
            state.pending.insert(id, answer);
        }
        if !self.send(&json!({ "id": id, "method": method, "params": params })) {
            self.state.lock().pending.remove(&id);
            return Err(RpcError::NotSent("connection writer stopped".into()));
        }
        match tokio::time::timeout(self.timeout, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RpcError::Lost("connection dropped".into())),
            Err(_) => {
                self.state.lock().pending.remove(&id);
                Err(RpcError::Lost(format!("{method} timed out")))
            }
        }
    }

    /// Routes `thread_id`'s notifications to `route`; refuses on a closed connection.
    fn route(&self, thread_id: &str, route: mpsc::UnboundedSender<Inbound>) -> bool {
        let mut state = self.state.lock();
        if state.closed.is_some() {
            return false;
        }
        state.routes.insert(thread_id.to_owned(), route);
        true
    }

    fn unroute(&self, thread_id: &str) -> Option<mpsc::UnboundedSender<Inbound>> {
        self.state.lock().routes.remove(thread_id)
    }

    fn dispatch(&self, text: &str) {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            tracing::debug!(%text, "unparsed codex message");
            return;
        };
        match (message.get("id"), message.get("method")) {
            (Some(id), Some(method)) => {
                tracing::warn!(%method, "codex server request refused; akort sessions run with approvalPolicy=never");
                self.send(&json!({
                    "id": id,
                    "error": { "code": -32601, "message": "akort does not serve codex server requests" },
                }));
            }
            (Some(id), None) => {
                let Some(answer) = id
                    .as_u64()
                    .and_then(|id| self.state.lock().pending.remove(&id))
                else {
                    return;
                };
                let result = match message.get("error") {
                    Some(error) => Err(RpcError::Rejected(
                        error.get("code").and_then(Value::as_i64).unwrap_or(0),
                        str_at(error, "/message").unwrap_or("error").to_owned(),
                    )),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = answer.send(result);
            }
            (None, Some(_)) => {
                let Some(thread_id) = str_at(&message, "/params/threadId") else {
                    return;
                };
                let route = self.state.lock().routes.get(thread_id).cloned();
                if let Some(route) = route {
                    let _ = route.send(Inbound::Event(message));
                }
            }
            (None, None) => {}
        }
    }

    /// Fails every pending request as lost and tells every routed session the connection is gone.
    fn close(&self, reason: &str) {
        let (pending, routes) = {
            let mut state = self.state.lock();
            if state.closed.is_some() {
                return;
            }
            state.closed = Some(reason.to_owned());
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.routes),
            )
        };
        for (_, answer) in pending {
            let _ = answer.send(Err(RpcError::Lost(reason.to_owned())));
        }
        for (_, route) in routes {
            let _ = route.send(Inbound::Closed(reason.to_owned()));
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.close("codex connection dropped");
        for task in self.tasks.lock().drain(..) {
            task.abort();
        }
    }
}

async fn write_loop(mut writer: OwnedWriteHalf, mut frames: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(frame) = frames.recv().await {
        if writer.write_all(&frame).await.is_err() {
            break;
        }
    }
    let _ = writer.shutdown().await;
}

async fn read_loop(conn: Weak<Conn>, mut reader: BufReader<OwnedReadHalf>) {
    let reason = loop {
        let message = ws::read_message(&mut reader).await;
        let Some(conn) = conn.upgrade() else {
            return;
        };
        match message {
            Ok(ws::Message::Text(text)) => conn.dispatch(&text),
            Ok(ws::Message::Ping(payload)) => {
                let _ = conn.outbound.send(ws::client_frame(ws::OP_PONG, &payload));
            }
            Ok(ws::Message::Close) => break "codex host closed its control socket".to_owned(),
            Err(error) => break format!("codex control socket: {error}"),
        }
    };
    if let Some(conn) = conn.upgrade() {
        conn.close(&reason);
    }
}

/// The host process identity recorded beside its socket so any daemon can stop it verifiably.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostRecord {
    pid: u32,
    start_identity: String,
    account_key: String,
}

/// A binding as recorded in the host's instance directory; `thread_id` is set once the session RPC returned.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BindingRecord {
    resume_attempt_id: String,
    session_gen: i64,
    session_bind_token: String,
    control_channel_uri: Option<String>,
    thread_id: Option<String>,
}

impl BindingRecord {
    fn binding(&self) -> SessionBinding {
        SessionBinding {
            resume_attempt_id: self.resume_attempt_id.clone(),
            session_gen: self.session_gen,
            session_bind_token: self.session_bind_token.clone(),
            control_channel_uri: self.control_channel_uri.clone(),
        }
    }
}

/// Writes `name` in `dir` via a synced temp file and rename, then syncs the directory.
fn write_durably(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), PoolError> {
    use std::io::Write;
    let fail = |err: std::io::Error| PoolError::Launch(format!("codex: writing {name}: {err}"));
    let temp = dir.join(format!(".{name}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp).map_err(fail)?;
    file.write_all(bytes).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    std::fs::rename(&temp, dir.join(name)).map_err(fail)?;
    std::fs::File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(fail)
}

/// A live connection to one `codex app-server` instance and the directory that records its bindings.
pub struct CodexHost {
    dir: PathBuf,
    conn: Arc<Conn>,
}

impl CodexHost {
    fn bindings_dir(&self) -> PathBuf {
        self.dir.join(BINDINGS_DIR)
    }

    fn read_record(&self, session_bind_token: &str) -> Result<Option<BindingRecord>, PoolError> {
        read_record(&self.bindings_dir().join(binding_file(session_bind_token)))
    }

    fn write_record(&self, record: &BindingRecord) -> Result<(), PoolError> {
        let bytes = serde_json::to_vec(record)
            .map_err(|error| PoolError::Launch(format!("codex: binding record: {error}")))?;
        write_durably(
            &self.bindings_dir(),
            &binding_file(&record.session_bind_token),
            &bytes,
        )
    }

    fn records(&self) -> Result<Vec<BindingRecord>, PoolError> {
        let entries = match std::fs::read_dir(self.bindings_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(PoolError::Launch(format!("codex: bindings: {error}"))),
        };
        let mut records = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let visible = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".json") && !name.starts_with('.'));
            if visible && let Some(record) = read_record(&path)? {
                records.push(record);
            }
        }
        Ok(records)
    }

    async fn loaded_threads(&self) -> Result<BTreeSet<String>, RpcError> {
        let mut loaded = BTreeSet::new();
        let mut cursor = Value::Null;
        loop {
            let page = self
                .conn
                .request("thread/loaded/list", json!({ "cursor": cursor }))
                .await?;
            loaded.extend(
                page.get("data")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
            match page.get("nextCursor").filter(|next| !next.is_null()) {
                Some(next) => cursor = next.clone(),
                None => return Ok(loaded),
            }
        }
    }
}

fn read_record(path: &Path) -> Result<Option<BindingRecord>, PoolError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| PoolError::Launch(format!("codex: {}: {error}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(PoolError::Launch(format!(
            "codex: {}: {error}",
            path.display()
        ))),
    }
}

/// Starts `codex app-server --listen unix://…` detached in its own process group so it outlives akortd.
pub struct CodexLauncher {
    config: CodexConfig,
    host: Arc<dyn ProcessHost>,
}

impl CodexLauncher {
    fn record_of(dir: &Path) -> Result<HostRecord, PoolError> {
        let bytes = std::fs::read(dir.join(HOST_FILE))
            .map_err(|error| PoolError::Unverified(format!("codex host record: {error}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| PoolError::Unverified(format!("codex host record: {error}")))
    }

    fn signal(&self, record: &HostRecord) -> Result<TerminateOutcome, PoolError> {
        let leader = SessionLaunch {
            pid: Some(record.pid),
            start_identity: Some(record.start_identity.clone()),
            external_session_id: String::new(),
            control_channel_uri: None,
            session_bind_token: String::new(),
            process_group_token: None,
        };
        terminate_verified(self.host.as_ref(), &leader)
    }

    async fn await_ready(
        &self,
        socket: &Path,
        record: &HostRecord,
    ) -> Result<Arc<Conn>, PoolError> {
        let deadline = Instant::now() + self.config.startup_timeout;
        let mut delay = Duration::from_millis(10);
        loop {
            let last = match Conn::open(socket, self.config.request_timeout).await {
                Ok(conn) => return Ok(conn),
                Err(error) => error,
            };
            if self.host.inspect(record.pid, &record.start_identity) != Liveness::Alive {
                return Err(PoolError::Launch(format!(
                    "codex app-server exited before listening ({last}); see {}",
                    socket.with_file_name(LOG_FILE).display()
                )));
            }
            if Instant::now() >= deadline {
                return Err(PoolError::Launch(format!(
                    "codex app-server not ready after {:?}: {last}",
                    self.config.startup_timeout
                )));
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(250));
        }
    }

    /// Drops a binding record by URI when no live session object remains for it.
    fn forget(&self, uri: &str, session_bind_token: &str) -> Result<(), PoolError> {
        let Some(dir) = socket_path(uri).and_then(|path| path.parent().map(Path::to_path_buf))
        else {
            return Ok(());
        };
        remove_record(&dir.join(BINDINGS_DIR), session_bind_token)
    }
}

fn remove_record(bindings_dir: &Path, session_bind_token: &str) -> Result<(), PoolError> {
    match std::fs::remove_file(bindings_dir.join(binding_file(session_bind_token))) {
        Ok(()) => std::fs::File::open(bindings_dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|error| PoolError::Launch(format!("codex: bindings: {error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(PoolError::Launch(format!("codex: bindings: {error}"))),
    }
}

impl HostLauncher for CodexLauncher {
    type Handle = CodexHost;

    fn start<'a>(
        &'a self,
        account_key: &'a str,
        instance_id: &'a str,
    ) -> Io<'a, Result<StartedHost<CodexHost>, PoolError>> {
        Box::pin(async move {
            let dir = self.config.state_dir.join(instance_id);
            let socket = dir.join(SOCKET_FILE);
            if socket.as_os_str().len() > SUN_PATH_MAX {
                return Err(PoolError::LaunchRefused(format!(
                    "codex: control socket path {} exceeds {SUN_PATH_MAX} bytes",
                    socket.display()
                )));
            }
            let mut dirs = std::fs::DirBuilder::new();
            dirs.recursive(true);
            std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
            dirs.create(dir.join(BINDINGS_DIR))
                .map_err(|error| PoolError::Launch(format!("codex: {}: {error}", dir.display())))?;
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(LOG_FILE))
                .map_err(|error| PoolError::Launch(format!("codex: opening log: {error}")))?;
            let log_err = log
                .try_clone()
                .map_err(|error| PoolError::Launch(format!("codex: opening log: {error}")))?;
            let uri = socket_uri(&socket);
            let mut command = std::process::Command::new(&self.config.binary);
            command
                .args(["app-server", "--listen", &uri])
                .current_dir(&dir)
                .envs(&self.config.env)
                .stdin(std::process::Stdio::null())
                .stdout(log)
                .stderr(log_err);
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
            let mut child = command.spawn().map_err(|error| {
                let message = format!("codex: spawning {:?}: {error}", self.config.binary);
                match error.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                        PoolError::LaunchRefused(message)
                    }
                    _ => PoolError::Launch(message),
                }
            })?;
            let pid = child.id();
            let Some(start_identity) = ProcfsHost::start_identity(pid) else {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PoolError::Launch(
                    "codex: app-server has no verifiable identity".into(),
                ));
            };
            // Reaps the host if it exits while akortd lives; after akortd exits, init adopts it.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            let record = HostRecord {
                pid,
                start_identity,
                account_key: account_key.to_owned(),
            };
            let ready = match serde_json::to_vec(&record) {
                Ok(bytes) => match write_durably(&dir, HOST_FILE, &bytes) {
                    Ok(()) => self.await_ready(&socket, &record).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(PoolError::Launch(format!("codex: host record: {error}"))),
            };
            match ready {
                Ok(conn) => Ok(StartedHost {
                    handle: CodexHost { dir, conn },
                    control_channel_uri: uri,
                }),
                Err(error) => {
                    if let Err(stop) = self.signal(&record) {
                        tracing::warn!(%stop, "could not stop a codex app-server that never became ready");
                    }
                    Err(error)
                }
            }
        })
    }

    fn connect<'a>(&'a self, uri: &'a str) -> Io<'a, Result<CodexHost, PoolError>> {
        Box::pin(async move {
            let socket = socket_path(uri)
                .ok_or_else(|| PoolError::Launch(format!("codex: not a unix:// URI: {uri}")))?;
            let dir = socket
                .parent()
                .ok_or_else(|| PoolError::Launch(format!("codex: no instance dir in {uri}")))?
                .to_path_buf();
            let conn = Conn::open(&socket, self.config.request_timeout)
                .await
                .map_err(|error| PoolError::Launch(format!("codex: {error}")))?;
            Ok(CodexHost { dir, conn })
        })
    }

    fn is_alive(&self, handle: &CodexHost) -> bool {
        handle.conn.is_open()
    }

    fn stop<'a>(&'a self, handle: &'a CodexHost) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            handle.conn.close("codex host stopped");
            let record = Self::record_of(&handle.dir)?;
            self.signal(&record).map(|_| ())
        })
    }

    fn write_binding<'a>(
        &'a self,
        handle: &'a CodexHost,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            handle.write_record(&BindingRecord {
                resume_attempt_id: binding.resume_attempt_id.clone(),
                session_gen: binding.session_gen,
                session_bind_token: binding.session_bind_token.clone(),
                control_channel_uri: binding.control_channel_uri.clone(),
                thread_id: None,
            })
        })
    }

    /// Only threads loaded in the live host count; an unconfirmed record is matched by its `threadSource` tag.
    fn bindings<'a>(
        &'a self,
        handle: &'a CodexHost,
    ) -> Io<'a, Result<Vec<HostBinding>, PoolError>> {
        Box::pin(async move {
            let records = handle.records()?;
            let rpc = |error: RpcError| error.into_pool("bindings");
            let loaded = handle.loaded_threads().await.map_err(rpc)?;
            let confirmed: BTreeSet<&str> = records
                .iter()
                .filter_map(|record| record.thread_id.as_deref())
                .collect();
            let mut tagged = BTreeMap::new();
            if records.iter().any(|record| record.thread_id.is_none()) {
                for thread_id in loaded.iter().filter(|id| !confirmed.contains(id.as_str())) {
                    let read = handle
                        .conn
                        .request("thread/read", json!({ "threadId": thread_id }))
                        .await
                        .map_err(rpc)?;
                    if let Some(tag) = str_at(&read, "/thread/threadSource") {
                        tagged.insert(tag.to_owned(), thread_id.clone());
                    }
                }
            }
            let mut held = Vec::with_capacity(records.len());
            for mut record in records {
                let external_session_id = match &record.thread_id {
                    Some(thread_id) => loaded.contains(thread_id).then(|| thread_id.clone()),
                    None => {
                        let found = tagged.get(&bind_tag(&record.session_bind_token)).cloned();
                        if let Some(thread_id) = &found {
                            record.thread_id = Some(thread_id.clone());
                            handle.write_record(&record)?;
                        }
                        found
                    }
                };
                held.push(HostBinding {
                    binding: record.binding(),
                    external_session_id,
                });
            }
            Ok(held)
        })
    }

    fn remove_binding<'a>(
        &'a self,
        handle: &'a CodexHost,
        session_bind_token: &'a str,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move { remove_record(&handle.bindings_dir(), session_bind_token) })
    }
}

struct Delivered {
    attempt: TurnAttempt,
    accepted: TurnAccepted,
    turn_id: String,
    cancel_requested: bool,
    /// Reported to the observer; an interrupt refused after this is a benign race, not a rejection.
    settled: bool,
}

#[derive(Default)]
struct Book {
    delivered: BTreeMap<String, Delivered>,
    /// `turn/start` was sent but its answer lost; the host may be running these.
    uncertain: BTreeSet<String>,
    closed: Option<String>,
}

/// The part of a session its event pump needs; it holds no host reference, so a dropped adapter frees the host.
struct Core {
    agent_id: String,
    /// The binding's own identity; every usage sample carries it, never the live session's.
    identity: SampleSession,
    model: Mutex<String>,
    /// The thread's cumulative `total.totalTokens` last counted; a snapshot that does not advance it repeats a call already counted.
    counted_total: Mutex<u64>,
    thread_id: String,
    book: Mutex<Book>,
}

/// One codex thread bound to an akort session, keyed in [`CodexAppServer`] by its `session_bind_token`.
struct Session {
    core: Arc<Core>,
    account_key: String,
    binding: SessionBinding,
    instance: Arc<HostInstance<CodexHost>>,
    events: mpsc::UnboundedSender<Inbound>,
    observer: Option<Arc<dyn TurnObserver>>,
    /// Created by this daemon, so it cannot hold a turn this daemon did not deliver.
    fresh: bool,
    /// Serialises `turn/start` per session so a retried intent is never sent twice.
    delivery: tokio::sync::Mutex<()>,
    pump: JoinHandle<()>,
}

impl Session {
    fn launch(&self) -> SessionLaunch {
        in_process_launch(self.core.thread_id.clone(), &self.binding)
    }
}

pub struct CodexAppServer {
    supervisor: SharedHostSupervisor<CodexLauncher>,
    observer: Option<Arc<dyn TurnObserver>>,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
}

impl CodexAppServer {
    pub fn new(host: Arc<dyn ProcessHost>, config: CodexConfig) -> Self {
        Self {
            supervisor: SharedHostSupervisor::new(CodexLauncher { config, host }),
            observer: None,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    pub fn observer(&self) -> Option<&Arc<dyn TurnObserver>> {
        self.observer.as_ref()
    }

    fn session(&self, launch: &SessionLaunch) -> Result<Arc<Session>, PoolError> {
        self.sessions
            .lock()
            .get(&launch.session_bind_token)
            .filter(|session| session.core.thread_id == launch.external_session_id)
            .cloned()
            .ok_or_else(|| {
                PoolError::Launch(format!(
                    "codex: no live session for {}",
                    launch.external_session_id
                ))
            })
    }

    /// The account's current host, which must be the one `binding` was prepared on.
    async fn bound_host(
        &self,
        key: &SessionKey,
        binding: &SessionBinding,
    ) -> Result<Arc<HostInstance<CodexHost>>, PoolError> {
        self.supervisor
            .reserve_binding(&key.account_key, binding)
            .await?;
        let instance = self.supervisor.ensure(&key.account_key).await?;
        if binding.control_channel_uri.as_deref() != Some(&instance.control_channel_uri) {
            return Err(PoolError::BindingMismatch(
                "codex host was replaced after prepare".into(),
            ));
        }
        Ok(instance)
    }

    /// Creates or loads a thread under `binding`; `resume` names the thread to load.
    async fn open(
        &self,
        key: &SessionKey,
        spec: &LaunchSpec,
        binding: &SessionBinding,
        resume: Option<&str>,
    ) -> Result<SessionLaunch, PoolError> {
        let instance = self.bound_host(key, binding).await?;
        let mut params = json!({ "cwd": spec.cwd, "approvalPolicy": "never" });
        if let Some(model) = &spec.model {
            params["model"] = json!(model);
        }
        let method = match resume {
            Some(thread_id) => {
                params["threadId"] = json!(thread_id);
                params["excludeTurns"] = json!(true);
                "thread/resume"
            }
            None => {
                params["threadSource"] = json!(bind_tag(&binding.session_bind_token));
                params["ephemeral"] = json!(false);
                "thread/start"
            }
        };
        let opened = match instance.handle.conn.request(method, params).await {
            Ok(opened) => opened,
            Err(error) => {
                if !matches!(error, RpcError::Lost(_))
                    && let Err(unbind) = self.supervisor.unbind(&key.account_key, binding).await
                {
                    tracing::warn!(%unbind, "could not drop a codex binding whose session RPC failed");
                }
                return Err(error.into_pool(method));
            }
        };
        let thread_id = str_at(&opened, "/thread/id")
            .filter(|id| resume.is_none_or(|wanted| wanted == *id))
            .ok_or_else(|| {
                PoolError::BindingMismatch(format!("codex {method} returned another thread"))
            })?
            .to_owned();
        match instance.handle.read_record(&binding.session_bind_token) {
            Ok(Some(mut record)) => {
                record.thread_id = Some(thread_id.clone());
                if let Err(error) = instance.handle.write_record(&record) {
                    tracing::warn!(%error, "codex binding left unconfirmed; reattach falls back to its tag");
                }
            }
            Ok(None) => {
                return Err(PoolError::BindingMismatch(
                    "codex binding record vanished during the session RPC".into(),
                ));
            }
            Err(error) => tracing::warn!(%error, "codex binding record unreadable"),
        }
        let session = self.attach(key, binding, instance, thread_id, resume.is_none())?;
        let model = str_at(&opened, "/model").map(str::to_owned);
        if let Some(model) = model.or_else(|| spec.model.clone()) {
            *session.core.model.lock() = model;
        }
        Ok(session.launch())
    }

    fn attach(
        &self,
        key: &SessionKey,
        binding: &SessionBinding,
        instance: Arc<HostInstance<CodexHost>>,
        thread_id: String,
        fresh: bool,
    ) -> Result<Arc<Session>, PoolError> {
        let (events, inbound) = mpsc::unbounded_channel();
        if !instance.handle.conn.route(&thread_id, events.clone()) {
            return Err(PoolError::Launch("codex host connection closed".into()));
        }
        let core = Arc::new(Core {
            agent_id: key.agent_id.clone(),
            identity: key.sample_session(binding.session_gen),
            model: Mutex::new(String::new()),
            counted_total: Mutex::new(0),
            thread_id,
            book: Mutex::new(Book::default()),
        });
        let pump = tokio::spawn(pump(core.clone(), inbound, self.observer.clone()));
        let session = Arc::new(Session {
            core,
            account_key: key.account_key.clone(),
            binding: binding.clone(),
            instance,
            events,
            observer: self.observer.clone(),
            fresh,
            delivery: tokio::sync::Mutex::new(()),
            pump,
        });
        let replaced = self
            .sessions
            .lock()
            .insert(binding.session_bind_token.clone(), session.clone());
        if let Some(replaced) = replaced {
            replaced.pump.abort();
        }
        Ok(session)
    }

    /// Stops routing a session's events and settles whatever it still had in flight.
    fn detach(&self, session: &Session, reason: &str) {
        let conn = &session.instance.handle.conn;
        if conn.unroute(&session.core.thread_id).is_some() {
            let _ = session.events.send(Inbound::Closed(reason.to_owned()));
        }
    }

    async fn reattach_live(
        &self,
        key: &SessionKey,
        binding: &SessionBinding,
    ) -> Result<Reattached, ReattachRefused> {
        let existing = self
            .sessions
            .lock()
            .get(&binding.session_bind_token)
            .cloned();
        if let Some(session) = existing {
            if session.binding != *binding {
                return Err(ReattachRefused::Mismatch);
            }
            if session.instance.handle.conn.is_open() {
                return Ok(Reattached {
                    launch: session.launch(),
                    session_gen: binding.session_gen,
                });
            }
            self.sessions.lock().remove(&binding.session_bind_token);
        }
        let target = self.supervisor.reattach(&key.account_key, binding).await?;
        let conn = target.instance.handle.conn.clone();
        let session = self
            .attach(
                key,
                binding,
                target.instance,
                target.external_session_id.clone(),
                false,
            )
            .map_err(|_| ReattachRefused::Mismatch)?;
        // A new connection only sees a loaded thread's events once it resumes (subscribes to) it.
        let subscribe = json!({ "threadId": target.external_session_id, "excludeTurns": true });
        let subscribed = conn
            .request("thread/resume", subscribe)
            .await
            .ok()
            .filter(|resumed| {
                str_at(resumed, "/thread/id") == Some(target.external_session_id.as_str())
            });
        let Some(subscribed) = subscribed else {
            self.sessions.lock().remove(&binding.session_bind_token);
            self.detach(&session, "codex reattach could not subscribe");
            return Err(ReattachRefused::Mismatch);
        };
        if let Some(model) = str_at(&subscribed, "/model") {
            model.clone_into(&mut session.core.model.lock());
        }
        Ok(Reattached {
            launch: session.launch(),
            session_gen: binding.session_gen,
        })
    }
}

impl Observed for CodexAppServer {
    fn with_observer(self, observer: Arc<dyn TurnObserver>) -> Self {
        CodexAppServer::with_observer(self, observer)
    }
}

impl RuntimeAdapter for CodexAppServer {
    fn adapter_key(&self) -> &'static str {
        "codex"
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
        Box::pin(self.open(key, spec, binding, None))
    }

    fn resume<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        external_session_id: &'a str,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(self.open(key, spec, binding, Some(external_session_id)))
    }

    fn reattach<'a>(
        &'a self,
        key: &'a SessionKey,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(self.reattach_live(key, binding))
    }

    /// Unbinds the session only; the shared host keeps serving the account's other sessions.
    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async move {
            let owned = self.sessions.lock().remove(&launch.session_bind_token);
            let Some(session) = owned else {
                if let Some(uri) = &launch.control_channel_uri {
                    self.supervisor
                        .launcher()
                        .forget(uri, &launch.session_bind_token)?;
                }
                return Ok(TerminateOutcome::NotRunning);
            };
            self.detach(&session, "codex session terminated");
            let conn = &session.instance.handle.conn;
            let unsubscribe = json!({ "threadId": session.core.thread_id });
            if let Err(error) = conn.request("thread/unsubscribe", unsubscribe).await {
                tracing::debug!(?error, "codex thread/unsubscribe failed");
            }
            self.supervisor
                .unbind(&session.account_key, &session.binding)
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
            let session = self.session(launch)?;
            let turn = turn.clone();
            // Detached so a dropped caller cannot leave a sent but unrecorded turn.
            tokio::spawn(deliver(session, turn))
                .await
                .map_err(|error| PoolError::Launch(format!("codex: delivery task: {error}")))?
        })
    }

    fn reconcile_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        intent_key: &'a str,
    ) -> Io<'a, TurnReconcile> {
        Box::pin(async move {
            let Ok(session) = self.session(launch) else {
                return TurnReconcile::Unknown(format!(
                    "codex session {} is not live in this daemon",
                    launch.external_session_id
                ));
            };
            let _delivery = session.delivery.lock().await;
            let book = session.core.book.lock();
            if let Some(delivered) = book.delivered.get(intent_key) {
                return TurnReconcile::Accepted(delivered.accepted.clone());
            }
            if book.uncertain.contains(intent_key) {
                return TurnReconcile::Unknown("codex turn/start answer was lost".into());
            }
            match session.fresh {
                true => TurnReconcile::NotExecuted,
                false => TurnReconcile::Unknown(
                    "codex session was resumed or reattached; earlier deliveries are not visible"
                        .into(),
                ),
            }
        })
    }

    /// Sends `turn/interrupt` for the attempt's codex turn; it settles `Cancelled` when codex reports it interrupted.
    fn cancel_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        attempt: &'a TurnAttempt,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            let session = self.session(launch)?;
            let turn_id = {
                let _delivery = session.delivery.lock().await;
                let mut book = session.core.book.lock();
                match book.delivered.get_mut(&attempt.intent_key) {
                    Some(delivered) if delivered.attempt == *attempt => {
                        delivered.cancel_requested = true;
                        delivered.turn_id.clone()
                    }
                    _ => return Ok(()),
                }
            };
            let interrupt = json!({ "threadId": session.core.thread_id, "turnId": turn_id });
            let refused = session
                .instance
                .handle
                .conn
                .request("turn/interrupt", interrupt)
                .await
                .err();
            match refused {
                None => Ok(()),
                Some(RpcError::Rejected(..)) if settled(&session.core, &attempt.intent_key) => {
                    Ok(())
                }
                Some(error) => Err(error.into_pool("turn/interrupt")),
            }
        })
    }
}

fn turn_input(turn: &TurnRequest) -> Value {
    let mut input = Vec::new();
    if let Some(replay) = &turn.replay {
        input.push(json!({ "type": "text", "text": render_replay(replay) }));
    }
    input.push(json!({ "type": "text", "text": turn.text }));
    Value::Array(input)
}

async fn deliver(session: Arc<Session>, turn: TurnRequest) -> Result<TurnAccepted, PoolError> {
    let _delivery = session.delivery.lock().await;
    let intent_key = &turn.attempt.intent_key;
    {
        let book = session.core.book.lock();
        if let Some(delivered) = book.delivered.get(intent_key) {
            return Ok(delivered.accepted.clone());
        }
        if book.uncertain.contains(intent_key) {
            return Err(PoolError::Launch(format!(
                "codex: delivery of {intent_key} has an unknown outcome; reconcile it"
            )));
        }
        if let Some(reason) = &book.closed {
            return Err(PoolError::Launch(format!(
                "codex: session closed: {reason}"
            )));
        }
    }
    let params = json!({
        "threadId": session.core.thread_id,
        "input": turn_input(&turn),
        "clientUserMessageId": intent_key,
    });
    let started = session
        .instance
        .handle
        .conn
        .request("turn/start", params)
        .await;
    let turn_id = match started {
        Ok(started) => str_at(&started, "/turn/id").map(str::to_owned),
        Err(RpcError::Lost(detail)) => {
            session
                .core
                .book
                .lock()
                .uncertain
                .insert(intent_key.clone());
            return Err(RpcError::Lost(detail).into_pool("turn/start"));
        }
        Err(error) => return Err(error.into_pool("turn/start")),
    };
    let Some(turn_id) = turn_id else {
        session
            .core
            .book
            .lock()
            .uncertain
            .insert(intent_key.clone());
        return Err(PoolError::Launch(
            "codex: turn/start answered without a turn id".into(),
        ));
    };
    let accepted = TurnAccepted {
        runtime_ack_id: format!("codex:{}:{turn_id}", session.core.thread_id),
    };
    let closed = {
        let mut book = session.core.book.lock();
        let settled = book.closed.is_some();
        book.delivered.insert(
            intent_key.clone(),
            Delivered {
                attempt: turn.attempt.clone(),
                accepted: accepted.clone(),
                turn_id: turn_id.clone(),
                cancel_requested: false,
                settled,
            },
        );
        match book.closed.clone() {
            Some(reason) => Some(reason),
            None => {
                let claim = Inbound::Claim(turn_id, turn.attempt.clone());
                session
                    .events
                    .send(claim)
                    .err()
                    .map(|_| "codex session closed".to_owned())
            }
        }
    };
    if let Some(reason) = closed
        && let Some(observer) = &session.observer
    {
        observer
            .on_turn_settled(
                &session.core.agent_id,
                &turn.attempt,
                TurnOutcome::Failed(reason),
            )
            .await;
    }
    Ok(accepted)
}

struct LiveTurn {
    attempt: TurnAttempt,
    usage: Option<Value>,
    /// Sum of every model call's `last` breakdown this turn.
    calls: CallUsage,
}

impl LiveTurn {
    fn new(attempt: TurnAttempt) -> Self {
        Self {
            attempt,
            usage: None,
            calls: CallUsage::default(),
        }
    }

    /// Adds `last` only when the thread's cumulative total advanced past what was already counted.
    fn add_call(&mut self, core: &Core, usage: &Value) {
        let total = u64_at(usage, "/total/totalTokens");
        {
            let mut counted = core.counted_total.lock();
            if total <= *counted {
                return;
            }
            *counted = total;
        }
        let input = u64_at(usage, "/last/inputTokens");
        let cached = u64_at(usage, "/last/cachedInputTokens");
        let calls = &mut self.calls;
        calls.uncached_input_tokens += input.saturating_sub(cached);
        calls.cached_read_tokens += cached;
        calls.output_tokens += u64_at(usage, "/last/outputTokens");
        calls.reasoning_tokens += u64_at(usage, "/last/reasoningOutputTokens");
        calls.context_window_tokens = u64_at(usage, "/modelContextWindow");
    }
}

/// Applies a session's inbound events in order, reporting each to the observer under its claimed attempt.
async fn pump(
    core: Arc<Core>,
    mut inbound: mpsc::UnboundedReceiver<Inbound>,
    observer: Option<Arc<dyn TurnObserver>>,
) {
    let observer = observer.as_deref();
    let mut turns: HashMap<String, LiveTurn> = HashMap::new();
    let mut orphans: VecDeque<(String, Value)> = VecDeque::new();
    while let Some(message) = inbound.recv().await {
        match message {
            Inbound::Claim(turn_id, attempt) => {
                turns.insert(turn_id.clone(), LiveTurn::new(attempt));
                let (held, kept): (VecDeque<_>, VecDeque<_>) =
                    orphans.drain(..).partition(|(id, _)| *id == turn_id);
                orphans = kept;
                for (_, event) in held {
                    apply(&core, &mut turns, &turn_id, &event, observer).await;
                }
            }
            Inbound::Event(event) => {
                let Some(turn_id) = str_at(&event, "/params/turnId")
                    .or_else(|| str_at(&event, "/params/turn/id"))
                    .map(str::to_owned)
                else {
                    continue;
                };
                if turns.contains_key(&turn_id) {
                    apply(&core, &mut turns, &turn_id, &event, observer).await;
                } else {
                    if orphans.len() >= ORPHAN_EVENTS_KEPT {
                        orphans.pop_front();
                    }
                    orphans.push_back((turn_id, event));
                }
            }
            Inbound::Closed(reason) => {
                core.book.lock().closed = Some(reason.clone());
                inbound.close();
                while let Ok(late) = inbound.try_recv() {
                    if let Inbound::Claim(turn_id, attempt) = late {
                        turns.insert(turn_id, LiveTurn::new(attempt));
                    }
                }
                for (turn_id, live) in turns.drain() {
                    let outcome = match settle(&core, &turn_id) {
                        true => TurnOutcome::Cancelled,
                        false => TurnOutcome::Failed(reason.clone()),
                    };
                    if let Some(observer) = observer {
                        observer
                            .on_turn_settled(&core.agent_id, &live.attempt, outcome)
                            .await;
                    }
                }
                return;
            }
        }
    }
}

/// Marks `turn_id` settled before it is reported; returns whether a cancel was requested for it.
fn settle(core: &Core, turn_id: &str) -> bool {
    let mut book = core.book.lock();
    let delivered = book
        .delivered
        .values_mut()
        .find(|delivered| delivered.turn_id == turn_id);
    delivered.is_some_and(|delivered| {
        delivered.settled = true;
        delivered.cancel_requested
    })
}

fn settled(core: &Core, intent_key: &str) -> bool {
    core.book
        .lock()
        .delivered
        .get(intent_key)
        .is_some_and(|delivered| delivered.settled)
}

fn changed_lines(diff: &str) -> u64 {
    diff.lines()
        .filter(|line| {
            (line.starts_with('+') && !line.starts_with("+++"))
                || (line.starts_with('-') && !line.starts_with("---"))
        })
        .count() as u64
}

fn tool_call(item: &Value) -> Option<ToolCallEvent> {
    let id = str_at(item, "/id")?.to_owned();
    let (name, arguments) = match str_at(item, "/type")? {
        "commandExecution" => (
            "shell".to_owned(),
            json!({ "command": item.get("command"), "cwd": item.get("cwd") }),
        ),
        "mcpToolCall" => (
            format!(
                "mcp__{}__{}",
                str_at(item, "/server").unwrap_or_default(),
                str_at(item, "/tool").unwrap_or_default()
            ),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "dynamicToolCall" => (
            str_at(item, "/tool").unwrap_or_default().to_owned(),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "fileChange" => (
            "apply_patch".to_owned(),
            json!({ "changes": item.get("changes") }),
        ),
        _ => return None,
    };
    Some(ToolCallEvent {
        id,
        name,
        arguments_json: arguments.to_string(),
    })
}

async fn apply(
    core: &Core,
    turns: &mut HashMap<String, LiveTurn>,
    turn_id: &str,
    event: &Value,
    observer: Option<&dyn TurnObserver>,
) {
    let Some(live) = turns.get_mut(turn_id) else {
        return;
    };
    let agent_id = core.agent_id.as_str();
    let params = event.get("params").unwrap_or(&Value::Null);
    match str_at(event, "/method").unwrap_or_default() {
        "item/agentMessage/delta" => {
            if let (Some(observer), Some(delta)) = (observer, str_at(params, "/delta")) {
                observer.on_text(agent_id, &live.attempt, delta).await;
            }
        }
        "item/started" => {
            if let (Some(observer), Some(call)) = (observer, params.get("item").and_then(tool_call))
            {
                observer.on_tool_call(agent_id, &live.attempt, call).await;
            }
        }
        "item/completed" => {
            let (Some(observer), Some(item)) = (observer, params.get("item")) else {
                return;
            };
            match str_at(item, "/type") {
                Some("commandExecution") => {
                    let sample = CommandSample {
                        command: str_at(item, "/command").unwrap_or_default().to_owned(),
                        output_bytes: str_at(item, "/aggregatedOutput").map_or(0, |out| out.len())
                            as u64,
                        elapsed: Duration::from_millis(u64_at(item, "/durationMs")),
                    };
                    observer.on_command(agent_id, sample).await;
                }
                Some("fileChange") if str_at(item, "/status") == Some("completed") => {
                    let changes = item.get("changes").and_then(Value::as_array);
                    for change in changes.into_iter().flatten() {
                        if let Some(path) = str_at(change, "/path") {
                            let loc = changed_lines(str_at(change, "/diff").unwrap_or_default());
                            observer.on_file_edit(agent_id, path, loc).await;
                        }
                    }
                }
                _ => {}
            }
        }
        "thread/tokenUsage/updated" => {
            if let Some(usage) = params.get("tokenUsage") {
                live.add_call(core, usage);
                live.usage = Some(usage.clone());
            }
        }
        "turn/completed" => {
            let Some(live) = turns.remove(turn_id) else {
                return;
            };
            let cancelled = settle(core, turn_id);
            let Some(observer) = observer else {
                return;
            };
            if let Some(usage) = &live.usage {
                let sample = UsageSample {
                    context_tokens: u64_at(usage, "/last/inputTokens"),
                    cumulative_input_tokens: u64_at(usage, "/total/inputTokens"),
                    elapsed: Duration::from_millis(u64_at(params, "/turn/durationMs")),
                    session: Some(core.identity.clone()),
                    call: Some(CallUsage {
                        call_key: live.attempt.intent_key.clone(),
                        model_key: core.model.lock().clone(),
                        ..live.calls.clone()
                    }),
                };
                observer.on_usage(agent_id, sample).await;
            }
            let outcome = match str_at(params, "/turn/status") {
                Some("interrupted") => TurnOutcome::Cancelled,
                Some("failed") => TurnOutcome::Failed(
                    str_at(params, "/turn/error/message")
                        .unwrap_or("codex turn failed")
                        .to_owned(),
                ),
                _ if cancelled => TurnOutcome::Cancelled,
                _ => TurnOutcome::Completed,
            };
            observer
                .on_turn_settled(agent_id, &live.attempt, outcome)
                .await;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn decode(bytes: Vec<u8>) -> Vec<String> {
        let mut reader = BufReader::new(std::io::Cursor::new(bytes));
        let mut texts = Vec::new();
        while let Ok(message) = ws::read_message(&mut reader).await {
            match message {
                ws::Message::Text(text) => texts.push(text),
                ws::Message::Ping(payload) => texts.push(format!("ping:{}", payload.len())),
                ws::Message::Close => texts.push("close".into()),
            }
        }
        texts
    }

    #[tokio::test]
    async fn frames_round_trip_every_length_class_and_fragments() {
        let lengths = [0, 125, 126, 300, 0xFFFF, 70_000];
        let mut stream = Vec::new();
        for len in lengths {
            stream.extend(ws::client_frame(ws::OP_TEXT, "x".repeat(len).as_bytes()));
        }
        stream.extend(ws::client_frame(ws::OP_PING, b"hi"));
        let mut first = ws::client_frame(ws::OP_TEXT, b"frag");
        first[0] &= 0x7F;
        stream.extend(first);
        stream.extend(ws::client_frame(ws::OP_PONG, b""));
        stream.extend(ws::client_frame(ws::OP_CONTINUATION, b"mented"));
        stream.extend(ws::client_frame(ws::OP_CLOSE, b""));
        let mut expected: Vec<String> = lengths.iter().map(|len| "x".repeat(*len)).collect();
        expected.extend(["ping:2".into(), "fragmented".into(), "close".into()]);
        assert_eq!(decode(stream).await, expected);
    }

    #[test]
    fn uris_and_record_names_stay_in_their_directory() {
        assert_eq!(
            socket_path("unix:///run/akort/codex/i/app.sock"),
            Some(PathBuf::from("/run/akort/codex/i/app.sock"))
        );
        assert_eq!(socket_path("unix://relative.sock"), None);
        assert_eq!(socket_path("ws://127.0.0.1:1"), None);
        assert_eq!(binding_file("bind:../x/y"), "bind____x_y.json");
        assert_eq!(
            changed_lines("--- a\n+++ b\n@@\n-old\n+new\n+more\n ctx\n"),
            3
        );
    }
}
