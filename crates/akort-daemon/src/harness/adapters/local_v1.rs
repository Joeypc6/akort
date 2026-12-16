//! In-process OpenAI-compatible `/v1` streaming: a session is daemon state, never a child.
//!
//! A session is a message transcript keyed by `external_session_id`. Each turn POSTs the transcript to
//! `{base_url}/v1/chat/completions` with `stream=true`; HTTP 200 headers are the acceptance point and a
//! spawned task then reports the SSE stream to the [`TurnObserver`]. Plain `http://` only: there is no TLS
//! connector in the dependency set, so h2 (ALPN) is unavailable and HTTP/1.1 keep-alive is pooled instead.
//!
//! Tool results arrive as ordinary user turn text, so an assistant message that made tool calls is followed
//! by placeholder `tool` messages to keep the transcript valid for strict servers.
//!
//! A turn's `replay` (committed transcript the session never saw) is appended ahead of the user text:
//! summary as `system`, agent messages as `assistant`, owner/coordinator messages as role-tagged `user`.
//! Sessions live only in daemon memory, so after a restart `reconcile_turn` reports `Unknown`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use parking_lot::Mutex;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use super::Observed;
use crate::Io;
use crate::harness::pool::{
    HandoffReplay, LaunchSpec, PoolError, ReattachRefused, Reattached, ReplayRole, RuntimeAdapter,
    RuntimeClass, SessionBinding, SessionKey, SessionLaunch, TerminateOutcome, ToolCallEvent,
    TurnAccepted, TurnAttempt, TurnObserver, TurnOutcome, TurnReconcile, TurnRequest,
    in_process_launch,
};
use crate::mcp::advisories::{CallUsage, SampleSession, UsageSample};

const ACCEPTED_INTENTS_KEPT: usize = 256;
const TOOL_RESULT_PLACEHOLDER: &str =
    "The result of this tool call is delivered in the next user message.";

/// A bearer secret that never prints: `Debug` is redacted and the bytes are zeroed on drop.
#[derive(Clone)]
pub struct ApiKey(Zeroizing<String>);

impl ApiKey {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(Zeroizing::new(secret.into()))
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

impl PartialEq for ApiKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_bytes().ct_eq(other.0.as_bytes()).into()
    }
}

impl Eq for ApiKey {}

/// Where the bearer token comes from; `Env` is read at each request so rotation needs no restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiKeySource {
    Env(String),
    Secret(ApiKey),
}

impl ApiKeySource {
    fn resolve(&self) -> Result<Option<Zeroizing<String>>, String> {
        let secret = match self {
            Self::Secret(key) => key.0.clone(),
            Self::Env(name) => match std::env::var(name) {
                Ok(value) => Zeroizing::new(value),
                Err(_) => return Err(format!("api key env var {name} is not set")),
            },
        };
        Ok((!secret.is_empty()).then_some(secret))
    }
}

/// Endpoint settings for the in-process `/v1` client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalV1Config {
    /// `http://host:port`, optionally with a path prefix; the adapter appends `/v1/chat/completions`.
    pub base_url: String,
    /// Used when the launch spec names no model.
    pub model: String,
    pub api_key: Option<ApiKeySource>,
    /// Bounds the wait for response headers and each gap between stream frames.
    pub request_timeout: Duration,
}

impl Default for LocalV1Config {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8000".into(),
            model: "default".into(),
            api_key: None,
            request_timeout: Duration::from_secs(120),
        }
    }
}

pub(crate) fn configured_key_endpoint_is_approved(endpoint: &str) -> bool {
    std::env::var("AKORT_LOCAL_V1_API_KEY_ENDPOINT")
        .ok()
        .as_deref()
        == Some(endpoint)
}

type HttpClient = Client<HttpConnector, Full<Bytes>>;

struct SessionState {
    transcript: Vec<Value>,
    accepted: VecDeque<(String, TurnAccepted)>,
    evicted_intents: bool,
    cumulative_input_tokens: u64,
}

/// Stays in `Session::active` until the turn settles so a cancelled turn's partial reply lands before the next turn starts.
struct ActiveTurn {
    attempt: TurnAttempt,
    cancel: Option<oneshot::Sender<()>>,
}

/// Intents whose request may have reached the server without an HTTP reply; never resent, never provably unexecuted.
#[derive(Default)]
struct UncertainIntents {
    keys: VecDeque<String>,
    overflowed: bool,
}

struct Session {
    agent_id: String,
    /// The binding the session was last opened under; a turn keeps the one it was delivered under.
    identity: Mutex<SampleSession>,
    model: Option<String>,
    config: LocalV1Config,
    configured: bool,
    started: Instant,
    state: tokio::sync::Mutex<SessionState>,
    uncertain: Mutex<UncertainIntents>,
    active: Mutex<Option<ActiveTurn>>,
}

/// Marks its intent uncertain on drop unless disarmed, so a failed or abandoned POST can never read as unexecuted.
struct InFlightPost<'a> {
    session: &'a Session,
    intent_key: &'a str,
    armed: bool,
}

impl<'a> InFlightPost<'a> {
    fn new(session: &'a Session, intent_key: &'a str) -> Self {
        Self {
            session,
            intent_key,
            armed: true,
        }
    }

    /// The server answered with an HTTP status, or the request provably never left.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightPost<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut uncertain = self.session.uncertain.lock();
        if !uncertain.keys.iter().any(|key| key == self.intent_key) {
            uncertain.keys.push_back(self.intent_key.to_owned());
        }
        if uncertain.keys.len() > ACCEPTED_INTENTS_KEPT {
            uncertain.keys.pop_front();
            uncertain.overflowed = true;
        }
    }
}

/// Whether a failed POST may already have reached the server.
enum PostFailure {
    NotSent(PoolError),
    MaybeSent(PoolError),
}

impl Session {
    fn new(
        agent_id: &str,
        identity: SampleSession,
        model: Option<String>,
        config: LocalV1Config,
        configured: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            agent_id: agent_id.to_owned(),
            identity: Mutex::new(identity),
            model,
            config,
            configured,
            started: Instant::now(),
            state: tokio::sync::Mutex::new(SessionState {
                transcript: Vec::new(),
                accepted: VecDeque::new(),
                evicted_intents: false,
                cumulative_input_tokens: 0,
            }),
            uncertain: Mutex::new(UncertainIntents::default()),
            active: Mutex::new(None),
        })
    }

    fn is_uncertain(&self, intent_key: &str) -> bool {
        self.uncertain
            .lock()
            .keys
            .iter()
            .any(|key| key == intent_key)
    }

    fn cancel_active(&self, attempt: Option<&TurnAttempt>) {
        let mut active = self.active.lock();
        if let Some(turn) = active.as_mut()
            && attempt.is_none_or(|attempt| turn.attempt == *attempt)
            && let Some(cancel) = turn.cancel.take()
        {
            let _ = cancel.send(());
        }
    }
}

pub struct LocalOpenAiV1 {
    config: LocalV1Config,
    client: HttpClient,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    observer: Option<Arc<dyn TurnObserver>>,
}

impl LocalOpenAiV1 {
    pub fn new(config: LocalV1Config) -> Self {
        let client = Client::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .build(HttpConnector::new());
        Self {
            config,
            client,
            sessions: Mutex::new(BTreeMap::new()),
            observer: None,
        }
    }

    pub fn with_observer(mut self, observer: Arc<dyn TurnObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    pub fn observer(&self) -> Option<&Arc<dyn TurnObserver>> {
        self.observer.as_ref()
    }

    fn completions_uri(config: &LocalV1Config) -> Result<Uri, PoolError> {
        let base = config.base_url.trim_end_matches('/');
        let uri: Uri = format!("{base}/v1/chat/completions")
            .parse()
            .map_err(|err| PoolError::LaunchRefused(format!("invalid base_url: {err}")))?;
        match uri.scheme_str() {
            Some("http") if uri.authority().is_some() => Ok(uri),
            _ => Err(PoolError::LaunchRefused(
                "local-v1 base_url must be http://host[:port] (no TLS connector is available)"
                    .into(),
            )),
        }
    }

    fn session(&self, external_session_id: &str) -> Result<Arc<Session>, PoolError> {
        self.sessions
            .lock()
            .get(external_session_id)
            .cloned()
            .ok_or_else(|| {
                PoolError::TurnRejected(format!("unknown local-v1 session {external_session_id}"))
            })
    }

    fn open_session(
        &self,
        external_session_id: String,
        key: &SessionKey,
        spec: &LaunchSpec,
        binding: &SessionBinding,
        keep_existing: bool,
    ) -> Result<SessionLaunch, PoolError> {
        let configured = spec.env.contains_key("AKORT_INTERNAL_LOCAL_V1_ENDPOINT");
        let mut config = self.config.clone();
        if configured {
            let provider = akort_proto::v1::LocalV1ProviderConfig {
                endpoint: spec
                    .env
                    .get("AKORT_INTERNAL_LOCAL_V1_ENDPOINT")
                    .cloned()
                    .unwrap_or_default(),
                model: spec
                    .env
                    .get("AKORT_INTERNAL_LOCAL_V1_MODEL")
                    .cloned()
                    .unwrap_or_default(),
                use_daemon_api_key: spec
                    .env
                    .get("AKORT_INTERNAL_LOCAL_V1_USE_KEY")
                    .is_some_and(|v| v == "true"),
            };
            akort_proto::validate_local_v1_config(&provider)
                .map_err(|e| PoolError::LaunchRefused(e.into()))?;
            if spec
                .model
                .as_deref()
                .is_some_and(|model| model != provider.model)
            {
                return Err(PoolError::LaunchRefused(
                    "local-v1 route model differs from configured model".into(),
                ));
            }
            if provider.use_daemon_api_key
                && !configured_key_endpoint_is_approved(&provider.endpoint)
            {
                return Err(PoolError::LaunchRefused(
                    "local-v1 endpoint is not approved for the daemon API key".into(),
                ));
            }
            config.base_url = provider.endpoint;
            config.model = provider.model;
            config.api_key = provider
                .use_daemon_api_key
                .then(|| ApiKeySource::Env("AKORT_LOCAL_V1_API_KEY".into()));
        }
        Self::completions_uri(&config)?;
        if let Some(source) = &config.api_key {
            source.resolve().map_err(PoolError::LaunchRefused)?;
        }
        let launch = in_process_launch(external_session_id, binding);
        binding.check(RuntimeClass::InProcess, &launch)?;
        let identity = key.sample_session(binding.session_gen);
        let mut sessions = self.sessions.lock();
        match sessions.get(&launch.external_session_id) {
            Some(kept) if keep_existing => {
                if kept.config != config || kept.model != spec.model {
                    return Err(PoolError::LaunchRefused(
                        "local-v1 session configuration changed".into(),
                    ));
                }
                *kept.identity.lock() = identity;
            }
            None if keep_existing && configured => {
                return Err(PoolError::LaunchRefused(
                    "local-v1 session endpoint identity cannot be verified after restart".into(),
                ));
            }
            _ => {
                sessions.insert(
                    launch.external_session_id.clone(),
                    Session::new(
                        &key.agent_id,
                        identity,
                        spec.model.clone(),
                        config,
                        configured,
                    ),
                );
            }
        }
        Ok(launch)
    }

    async fn post(
        &self,
        config: &LocalV1Config,
        uri: &Uri,
        body: Vec<u8>,
    ) -> Result<http::Response<Incoming>, PostFailure> {
        let not_sent = PostFailure::NotSent;
        if matches!(&config.api_key, Some(ApiKeySource::Env(name)) if name == "AKORT_LOCAL_V1_API_KEY")
            && !configured_key_endpoint_is_approved(&config.base_url)
        {
            return Err(not_sent(PoolError::TurnRejected(
                "local-v1 endpoint is not approved for the daemon API key".into(),
            )));
        }
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "text/event-stream")
            .body(Full::new(Bytes::from(body)))
            .map_err(|err| not_sent(PoolError::Launch(format!("building request: {err}"))))?;
        if let Some(source) = &config.api_key
            && let Some(secret) = source
                .resolve()
                .map_err(|err| not_sent(PoolError::TurnRejected(err)))?
        {
            let mut value =
                HeaderValue::from_str(&format!("Bearer {}", secret.as_str())).map_err(|_| {
                    not_sent(PoolError::TurnRejected(
                        "api key is not a valid header value".into(),
                    ))
                })?;
            value.set_sensitive(true);
            request.headers_mut().insert(AUTHORIZATION, value);
        }
        let timeout = config.request_timeout;
        match tokio::time::timeout(timeout, self.client.request(request)).await {
            Err(_) => Err(PostFailure::MaybeSent(PoolError::Launch(format!(
                "no response headers within {timeout:?}; the request may have been executed"
            )))),
            Ok(Err(err)) if err.is_connect() => Err(not_sent(PoolError::Launch(format!(
                "connect failed: {err}"
            )))),
            Ok(Err(err)) => Err(PostFailure::MaybeSent(PoolError::Launch(format!(
                "request failed after it may have been sent: {err}"
            )))),
            Ok(Ok(response)) => Ok(response),
        }
    }
}

impl Observed for LocalOpenAiV1 {
    fn with_observer(self, observer: Arc<dyn TurnObserver>) -> Self {
        LocalOpenAiV1::with_observer(self, observer)
    }
}

fn classify_status(status: StatusCode, body: &str) -> PoolError {
    let snippet: String = body.chars().take(300).collect();
    let detail = format!("HTTP {status}: {snippet}");
    if status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
    {
        PoolError::Launch(detail)
    } else {
        PoolError::TurnRejected(detail)
    }
}

/// Chat messages priming a replacement session: the summary as `system`, then the transcript in order.
fn replay_messages(replay: &HandoffReplay) -> Vec<Value> {
    let summary = replay.summary.iter().map(|summary| {
        json!({
            "role": "system",
            "content": format!(
                "Summary of the earlier conversation (transcript {}..={}):\n{summary}",
                replay.covered_from, replay.covered_to
            ),
        })
    });
    let messages = replay.messages.iter().map(|message| match message.role {
        ReplayRole::Agent => json!({ "role": "assistant", "content": message.text }),
        ReplayRole::System => json!({ "role": "system", "content": message.text }),
        role @ (ReplayRole::Owner | ReplayRole::Coordinator) => {
            json!({ "role": "user", "content": format!("[{role}] {}", message.text) })
        }
    });
    summary.chain(messages).collect()
}

/// Placeholder `tool` replies for tool calls the last assistant message left unanswered.
fn answer_dangling_tool_calls(transcript: &mut Vec<Value>) {
    let Some(last) = transcript.last() else {
        return;
    };
    if last["role"] != "assistant" {
        return;
    }
    let ids: Vec<String> = last["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|call| call["id"].as_str().map(str::to_owned))
        .collect();
    for id in ids {
        transcript.push(json!({
            "role": "tool",
            "tool_call_id": id,
            "content": TOOL_RESULT_PLACEHOLDER,
        }));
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

#[derive(Default)]
struct ToolCallAssembly {
    id: String,
    name: String,
    arguments: String,
}

/// An OpenAI-compatible `usage` object; `prompt` includes `cached`, `completion` includes `reasoning`.
#[derive(Clone, Copy)]
struct StreamUsage {
    prompt: u64,
    completion: u64,
    cached: u64,
    reasoning: u64,
}

#[derive(Default)]
struct TurnStream {
    text: String,
    tool_calls: BTreeMap<u64, ToolCallAssembly>,
    finished: bool,
    done: bool,
    usage: Option<StreamUsage>,
    error: Option<String>,
}

impl TurnStream {
    /// Folds one SSE payload in; returns the text delta and whether tool calls just became final.
    fn apply(&mut self, payload: &str) -> (Option<String>, bool) {
        if payload.trim() == "[DONE]" {
            self.done = true;
            return (None, false);
        }
        let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
            self.error = Some(format!("malformed stream chunk: {payload}"));
            return (None, false);
        };
        if let Some(error) = chunk.get("error") {
            self.error = Some(
                error["message"]
                    .as_str()
                    .map_or_else(|| error.to_string(), str::to_owned),
            );
            return (None, false);
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| usage.is_object()) {
            let tokens =
                |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
            self.usage = Some(StreamUsage {
                prompt: tokens("/prompt_tokens"),
                completion: tokens("/completion_tokens"),
                cached: tokens("/prompt_tokens_details/cached_tokens"),
                reasoning: tokens("/completion_tokens_details/reasoning_tokens"),
            });
        }
        let Some(choice) = chunk["choices"].get(0) else {
            return (None, false);
        };
        let delta = &choice["delta"];
        let text = delta["content"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        if let Some(text) = &text {
            self.text.push_str(text);
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            let entry = self
                .tool_calls
                .entry(call["index"].as_u64().unwrap_or(0))
                .or_default();
            if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty()) {
                entry.id = id.to_owned();
            }
            if let Some(name) = call["function"]["name"].as_str() {
                entry.name.push_str(name);
            }
            if let Some(arguments) = call["function"]["arguments"].as_str() {
                entry.arguments.push_str(arguments);
            }
        }
        let finishes = choice["finish_reason"].as_str().is_some() && !self.finished;
        if finishes {
            self.finished = true;
        }
        (text, finishes)
    }

    fn tool_call_events(&self, turn_id: &str) -> Result<Vec<ToolCallEvent>, String> {
        self.tool_calls
            .iter()
            .map(|(index, call)| {
                if call.name.is_empty() {
                    return Err(format!("tool call at index {index} has no name"));
                }
                Ok(ToolCallEvent {
                    id: if call.id.is_empty() {
                        format!("call_{turn_id}_{index}")
                    } else {
                        call.id.clone()
                    },
                    name: call.name.clone(),
                    arguments_json: if call.arguments.is_empty() {
                        "{}".into()
                    } else {
                        call.arguments.clone()
                    },
                })
            })
            .collect()
    }

    fn assistant_message(&self, tool_calls: &[ToolCallEvent]) -> Option<Value> {
        if self.text.is_empty() && tool_calls.is_empty() {
            return None;
        }
        let mut message = json!({ "role": "assistant", "content": self.text });
        if !tool_calls.is_empty() {
            message["tool_calls"] = tool_calls
                .iter()
                .map(|call| {
                    json!({
                        "id": call.id,
                        "type": "function",
                        "function": { "name": call.name, "arguments": call.arguments_json },
                    })
                })
                .collect();
        }
        Some(message)
    }
}

struct TurnTask {
    session: Arc<Session>,
    observer: Option<Arc<dyn TurnObserver>>,
    attempt: TurnAttempt,
    identity: SampleSession,
    model: String,
    response: Option<http::Response<Incoming>>,
    idle_timeout: Duration,
    cancel: oneshot::Receiver<()>,
}

impl TurnTask {
    async fn run(mut self) {
        let agent_id = self.session.agent_id.clone();
        let mut sse = SseDecoder::default();
        let mut stream = TurnStream::default();
        let mut tool_events = Vec::new();
        let mut outcome = TurnOutcome::Completed;
        let mut response = self.response.take().expect("turn task runs once");
        let body = response.body_mut();
        'frames: loop {
            let frame = tokio::select! {
                biased;
                _ = &mut self.cancel => {
                    outcome = TurnOutcome::Cancelled;
                    break;
                }
                frame = tokio::time::timeout(self.idle_timeout, body.frame()) => frame,
            };
            let data = match frame {
                Err(_) => {
                    outcome =
                        TurnOutcome::Failed(format!("stream stalled for {:?}", self.idle_timeout));
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(err))) => {
                    outcome = TurnOutcome::Failed(format!("stream read failed: {err}"));
                    break;
                }
                Ok(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => data,
                    Err(_) => continue,
                },
            };
            for payload in sse.push(&data) {
                let (text, finishes) = stream.apply(&payload);
                if let Some(error) = stream.error.take() {
                    outcome = TurnOutcome::Failed(error);
                    break 'frames;
                }
                if let (Some(text), Some(observer)) = (text, &self.observer) {
                    observer.on_text(&agent_id, &self.attempt, &text).await;
                }
                if finishes {
                    match stream.tool_call_events(&self.attempt.turn_id) {
                        Ok(events) => {
                            for event in &events {
                                if let Some(observer) = &self.observer {
                                    observer
                                        .on_tool_call(&agent_id, &self.attempt, event.clone())
                                        .await;
                                }
                            }
                            tool_events = events;
                        }
                        Err(error) => {
                            outcome = TurnOutcome::Failed(error);
                            break 'frames;
                        }
                    }
                }
                if stream.done {
                    break 'frames;
                }
            }
        }
        drop(response);
        if outcome == TurnOutcome::Completed && !stream.finished {
            outcome = TurnOutcome::Failed("stream ended before a finish reason".into());
        }
        self.settle(stream, tool_events, outcome).await;
    }

    async fn settle(
        &self,
        stream: TurnStream,
        tool_events: Vec<ToolCallEvent>,
        outcome: TurnOutcome,
    ) {
        let usage = stream.usage;
        let (cumulative, elapsed) = {
            let mut state = self.session.state.lock().await;
            if let Some(message) = stream.assistant_message(&tool_events) {
                state.transcript.push(message);
            }
            if let Some(usage) = usage {
                state.cumulative_input_tokens += usage.prompt;
            }
            (
                state.cumulative_input_tokens,
                self.session.started.elapsed(),
            )
        };
        {
            let mut active = self.session.active.lock();
            if active
                .as_ref()
                .is_some_and(|turn| turn.attempt == self.attempt)
            {
                *active = None;
            }
        }
        let Some(observer) = &self.observer else {
            return;
        };
        let agent_id = &self.session.agent_id;
        if let Some(usage) = usage {
            let call = CallUsage {
                call_key: self.attempt.intent_key.clone(),
                model_key: self.model.clone(),
                uncached_input_tokens: usage.prompt.saturating_sub(usage.cached),
                cached_read_tokens: usage.cached,
                output_tokens: usage.completion,
                reasoning_tokens: usage.reasoning,
                ..CallUsage::default()
            };
            observer
                .on_usage(
                    agent_id,
                    UsageSample {
                        context_tokens: usage.prompt + usage.completion,
                        cumulative_input_tokens: cumulative,
                        elapsed,
                        session: Some(self.identity.clone()),
                        call: Some(call),
                    },
                )
                .await;
        }
        observer
            .on_turn_settled(agent_id, &self.attempt, outcome)
            .await;
    }
}

impl RuntimeAdapter for LocalOpenAiV1 {
    fn adapter_key(&self) -> &'static str {
        "local-v1"
    }

    fn runtime_class(&self) -> RuntimeClass {
        RuntimeClass::InProcess
    }

    fn spawn<'a>(
        &'a self,
        key: &'a SessionKey,
        spec: &'a LaunchSpec,
        binding: &'a SessionBinding,
    ) -> Io<'a, Result<SessionLaunch, PoolError>> {
        Box::pin(async move {
            self.open_session(uuid::Uuid::now_v7().to_string(), key, spec, binding, false)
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
            self.open_session(external_session_id.to_owned(), key, spec, binding, true)
        })
    }

    fn reattach<'a>(
        &'a self,
        _key: &'a SessionKey,
        _binding: &'a SessionBinding,
    ) -> Io<'a, Result<Reattached, ReattachRefused>> {
        Box::pin(async { Err(ReattachRefused::NotReconnectable) })
    }

    fn terminate<'a>(
        &'a self,
        launch: &'a SessionLaunch,
    ) -> Io<'a, Result<TerminateOutcome, PoolError>> {
        Box::pin(async move {
            let session = self.sessions.lock().remove(&launch.external_session_id);
            if let Some(session) = session {
                session.cancel_active(None);
            }
            Ok(TerminateOutcome::NotRunning)
        })
    }

    fn deliver_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        turn: &'a TurnRequest,
    ) -> Io<'a, Result<TurnAccepted, PoolError>> {
        Box::pin(async move {
            let attempt = &turn.attempt;
            let session = self.session(&launch.external_session_id)?;
            let uri = Self::completions_uri(&session.config)?;
            let mut state = session.state.lock().await;
            if let Some((_, accepted)) = state
                .accepted
                .iter()
                .find(|(intent_key, _)| *intent_key == attempt.intent_key)
            {
                return Ok(accepted.clone());
            }
            if session.is_uncertain(&attempt.intent_key) {
                return Err(PoolError::Launch(format!(
                    "intent {} may already have been executed by the server; not resending",
                    attempt.intent_key
                )));
            }
            if let Some(active) = session.active.lock().as_ref() {
                return Err(PoolError::Launch(format!(
                    "session busy: turn {} is still streaming",
                    active.attempt.turn_id
                )));
            }
            let mut pending = state.transcript.clone();
            if session.configured && pending.is_empty() && turn.replay.is_some() {
                return Err(PoolError::TurnRejected(
                    "local-v1 replay endpoint identity cannot be verified".into(),
                ));
            }
            answer_dangling_tool_calls(&mut pending);
            if let Some(replay) = &turn.replay {
                pending.extend(replay_messages(replay));
            }
            pending.push(json!({ "role": "user", "content": turn.text }));
            let model = session
                .model
                .clone()
                .unwrap_or_else(|| session.config.model.clone());
            let body = serde_json::to_vec(&json!({
                "model": &model,
                "messages": pending,
                "stream": true,
                "stream_options": { "include_usage": true },
            }))
            .map_err(|err| PoolError::Launch(format!("encoding request: {err}")))?;

            let mut in_flight = InFlightPost::new(&session, &attempt.intent_key);
            let mut response = match self.post(&session.config, &uri, body).await {
                Ok(response) => response,
                Err(PostFailure::NotSent(err)) => {
                    in_flight.disarm();
                    return Err(err);
                }
                Err(PostFailure::MaybeSent(err)) => return Err(err),
            };
            in_flight.disarm();
            drop(in_flight);
            if response.status() != StatusCode::OK {
                let status = response.status();
                let text = tokio::time::timeout(
                    self.config.request_timeout,
                    response.body_mut().collect(),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .map(|collected| String::from_utf8_lossy(&collected.to_bytes()).into_owned())
                .unwrap_or_default();
                return Err(classify_status(status, &text));
            }

            let accepted = TurnAccepted {
                runtime_ack_id: format!("local-v1:{}", uuid::Uuid::now_v7()),
            };
            state.transcript = pending;
            state
                .accepted
                .push_back((attempt.intent_key.clone(), accepted.clone()));
            if state.accepted.len() > ACCEPTED_INTENTS_KEPT {
                state.accepted.pop_front();
                state.evicted_intents = true;
            }
            let (cancel_tx, cancel_rx) = oneshot::channel();
            *session.active.lock() = Some(ActiveTurn {
                attempt: attempt.clone(),
                cancel: Some(cancel_tx),
            });
            drop(state);
            let identity = session.identity.lock().clone();
            tokio::spawn(
                TurnTask {
                    session,
                    observer: self.observer.clone(),
                    attempt: attempt.clone(),
                    identity,
                    model,
                    response: Some(response),
                    idle_timeout: self.config.request_timeout,
                    cancel: cancel_rx,
                }
                .run(),
            );
            Ok(accepted)
        })
    }

    fn reconcile_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        intent_key: &'a str,
    ) -> Io<'a, TurnReconcile> {
        Box::pin(async move {
            let Ok(session) = self.session(&launch.external_session_id) else {
                return TurnReconcile::Unknown(format!(
                    "session {} is not resident (daemon restarted or terminated)",
                    launch.external_session_id
                ));
            };
            let state = session.state.lock().await;
            match state.accepted.iter().find(|(key, _)| key == intent_key) {
                Some((_, accepted)) => TurnReconcile::Accepted(accepted.clone()),
                None if session.is_uncertain(intent_key) => TurnReconcile::Unknown(
                    "the request may have reached the server before its response was lost".into(),
                ),
                None if state.evicted_intents || session.uncertain.lock().overflowed => {
                    TurnReconcile::Unknown(
                        "accepted-intent history was trimmed; cannot prove the intent never ran"
                            .into(),
                    )
                }
                None => TurnReconcile::NotExecuted,
            }
        })
    }

    fn cancel_turn<'a>(
        &'a self,
        launch: &'a SessionLaunch,
        attempt: &'a TurnAttempt,
    ) -> Io<'a, Result<(), PoolError>> {
        Box::pin(async move {
            if let Ok(session) = self.session(&launch.external_session_id) {
                // Waits for an in-flight deliver_turn so a cancel cannot slip in before its acceptance.
                let _accepting = session.state.lock().await;
                session.cancel_active(Some(attempt));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_decoder_handles_split_chunks_crlf_and_multiline_data() {
        let mut sse = SseDecoder::default();
        assert!(sse.push(b"data: {\"a\"").is_empty());
        assert_eq!(sse.push(b":1}\r\n\r\n: ping\n"), vec!["{\"a\":1}"]);
        assert_eq!(
            sse.push(b"event: x\ndata: one\ndata:two\n\ndata: [DONE]\n\n"),
            vec!["one\ntwo", "[DONE]"]
        );
    }

    #[test]
    fn turn_stream_assembles_interleaved_tool_calls_by_index() {
        let mut stream = TurnStream::default();
        for payload in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c0","function":{"name":"read","arguments":"{\"p"}},{"index":1,"id":"c1","function":{"name":"write","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"q\":2}"}},{"index":0,"function":{"arguments":"\":1}"}}]}}]}"#,
        ] {
            assert_eq!(stream.apply(payload), (None, false));
        }
        assert_eq!(
            stream.apply(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#),
            (None, true)
        );
        let events = stream.tool_call_events("t").unwrap();
        assert_eq!(
            events
                .iter()
                .map(|e| (e.id.as_str(), e.name.as_str(), e.arguments_json.as_str()))
                .collect::<Vec<_>>(),
            vec![("c0", "read", "{\"p\":1}"), ("c1", "write", "{\"q\":2}")]
        );
    }

    #[test]
    fn nameless_tool_call_and_stream_errors_fail() {
        let mut stream = TurnStream::default();
        stream.apply(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}}]}"#,
        );
        assert!(stream.tool_call_events("t").is_err());
        stream.apply(r#"{"error":{"message":"overloaded"}}"#);
        assert_eq!(stream.error.as_deref(), Some("overloaded"));
    }

    #[test]
    fn status_classification_separates_transient_from_permanent() {
        let class = |status| classify_status(status, "x");
        assert!(matches!(
            class(StatusCode::TOO_MANY_REQUESTS),
            PoolError::Launch(_)
        ));
        assert!(matches!(
            class(StatusCode::REQUEST_TIMEOUT),
            PoolError::Launch(_)
        ));
        assert!(matches!(
            class(StatusCode::BAD_GATEWAY),
            PoolError::Launch(_)
        ));
        assert!(matches!(
            class(StatusCode::UNAUTHORIZED),
            PoolError::TurnRejected(_)
        ));
        assert!(matches!(
            class(StatusCode::NOT_FOUND),
            PoolError::TurnRejected(_)
        ));
    }

    #[test]
    fn api_key_never_prints() {
        let config = LocalV1Config {
            api_key: Some(ApiKeySource::Secret(ApiKey::new("sk-hunter2"))),
            ..LocalV1Config::default()
        };
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn dangling_tool_calls_get_placeholder_results() {
        let mut transcript = vec![
            json!({"role":"user","content":"hi"}),
            json!({"role":"assistant","content":"","tool_calls":[{"id":"c0"},{"id":"c1"}]}),
        ];
        answer_dangling_tool_calls(&mut transcript);
        assert_eq!(transcript.len(), 4);
        assert_eq!(transcript[3]["tool_call_id"], "c1");
        answer_dangling_tool_calls(&mut transcript);
        assert_eq!(transcript.len(), 4);
    }
}
