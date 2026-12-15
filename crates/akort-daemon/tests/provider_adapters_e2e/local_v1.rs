use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use akort_daemon::Io;
use akort_daemon::harness::pool::{
    AdapterRegistry, HandoffReplay, LaunchSpec, LocalOpenAiV1, LocalV1Config, PoolError, Prepared,
    ReattachRefused, ReplayMessage, ReplayRole, RuntimeAdapter, SessionBinding, SessionKey,
    SessionLaunch, ToolCallEvent, TurnAttempt, TurnObserver, TurnOutcome, TurnReconcile,
    TurnRequest,
};
use akort_daemon::mcp::advisories::{CommandSample, UsageSample};
use akort_daemon::process::ProcfsHost;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio_stream::wrappers::ReceiverStream;

use akort_daemon::harness::adapters::local_v1::{ApiKey, ApiKeySource};

#[test]
fn registered_in_production() {
    let registry = AdapterRegistry::production(Arc::new(ProcfsHost));
    let adapter = registry
        .get("local-v1")
        .expect("local-v1 adapter registered");
    assert_eq!(adapter.adapter_key(), "local-v1");
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Text(String),
    Tool(ToolCallEvent),
    Settled(String, TurnOutcome),
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<Event>>,
    usage: Mutex<Vec<UsageSample>>,
    attempts: Mutex<Vec<TurnAttempt>>,
    changed: Notify,
}

impl Recorder {
    fn push(&self, event: Event) {
        self.events.lock().push(event);
        self.changed.notify_waiters();
    }

    async fn settled(&self, turn_id: &str) -> TurnOutcome {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let found = self.events.lock().iter().find_map(|event| match event {
                Event::Settled(id, outcome) if id == turn_id => Some(outcome.clone()),
                _ => None,
            });
            if let Some(outcome) = found {
                return outcome;
            }
            tokio::time::timeout(Duration::from_secs(10), notified)
                .await
                .expect("turn never settled");
        }
    }

    fn events(&self) -> Vec<Event> {
        self.events.lock().clone()
    }

    fn settled_count(&self, turn_id: &str) -> usize {
        self.events()
            .iter()
            .filter(|event| matches!(event, Event::Settled(id, _) if id == turn_id))
            .count()
    }
}

impl TurnObserver for Recorder {
    fn on_usage<'a>(&'a self, _agent_id: &'a str, sample: UsageSample) -> Io<'a, ()> {
        Box::pin(async move { self.usage.lock().push(sample) })
    }

    fn on_file_edit<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_command<'a>(&'a self, _: &'a str, _: CommandSample) -> Io<'a, ()> {
        Box::pin(async {})
    }

    fn on_text<'a>(&'a self, _: &'a str, attempt: &'a TurnAttempt, delta: &'a str) -> Io<'a, ()> {
        Box::pin(async move {
            self.attempts.lock().push(attempt.clone());
            self.push(Event::Text(delta.to_owned()))
        })
    }

    fn on_tool_call<'a>(
        &'a self,
        _: &'a str,
        attempt: &'a TurnAttempt,
        call: ToolCallEvent,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            self.attempts.lock().push(attempt.clone());
            self.push(Event::Tool(call))
        })
    }

    fn on_turn_settled<'a>(
        &'a self,
        _: &'a str,
        attempt: &'a TurnAttempt,
        outcome: TurnOutcome,
    ) -> Io<'a, ()> {
        Box::pin(async move {
            self.attempts.lock().push(attempt.clone());
            self.push(Event::Settled(attempt.turn_id.clone(), outcome))
        })
    }
}

/// What the fake server does with the next request.
enum Script {
    /// Complete SSE body, sent in one go.
    Chunks(Vec<String>),
    /// Send `chunks`, then hold the stream open until the client goes away.
    Hang(Vec<String>),
    /// Send the first chunks, hold the stream until the gate opens (`notify_one`), then send the rest.
    Gated(Vec<String>, Arc<Notify>, Vec<String>),
    Status(StatusCode, &'static str),
    /// Read the request, then never send response headers.
    Stall,
}

struct Server {
    scripts: Mutex<Vec<Script>>,
    requests: Mutex<Vec<(HeaderMap, Value)>>,
    disconnected: Notify,
    disconnects: Mutex<u32>,
    arrived: Notify,
}

fn sse(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn delta(content: &str) -> String {
    sse(json!({"choices":[{"index":0,"delta":{"content":content}}]}))
}

fn finish(reason: &str) -> String {
    sse(json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}))
}

fn usage(prompt: u64, completion: u64) -> String {
    sse(json!({"choices":[],"usage":{"prompt_tokens":prompt,"completion_tokens":completion}}))
}

fn done() -> String {
    "data: [DONE]\n\n".into()
}

struct DisconnectGuard(Arc<Server>);

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        *self.0.disconnects.lock() += 1;
        self.0.disconnected.notify_waiters();
    }
}

async fn completions(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap();
    server.requests.lock().push((headers, request));
    server.arrived.notify_one();
    let script = server.scripts.lock().remove(0);
    let (chunks, hang, gated) = match script {
        Script::Stall => std::future::pending().await,
        Script::Status(status, text) => {
            return Response::builder()
                .status(status)
                .body(Body::from(text))
                .unwrap();
        }
        Script::Chunks(chunks) => (chunks, false, None),
        Script::Hang(chunks) => (chunks, true, None),
        Script::Gated(first, gate, rest) => (first, false, Some((gate, rest))),
    };
    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(8);
    let guard = hang.then(|| DisconnectGuard(server.clone()));
    tokio::spawn(async move {
        let _guard = guard;
        for chunk in chunks {
            if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                return;
            }
        }
        if let Some((gate, rest)) = gated {
            gate.notified().await;
            for chunk in rest {
                if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                    return;
                }
            }
        }
        if hang {
            tx.closed().await;
        }
    });
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap()
}

async fn serve(scripts: Vec<Script>) -> (String, Arc<Server>) {
    let server = Arc::new(Server {
        scripts: Mutex::new(scripts),
        requests: Mutex::default(),
        disconnected: Notify::new(),
        disconnects: Mutex::new(0),
        arrived: Notify::new(),
    });
    let app = Router::new()
        .route("/v1/chat/completions", post(completions))
        .with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base_url, server)
}

/// Reads each request in full, counts it, then closes the socket without answering.
async fn serve_dropping_after_body() -> (String, Arc<Mutex<u32>>) {
    use tokio::io::AsyncReadExt;

    let received = Arc::new(Mutex::new(0u32));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let counter = received.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let read = socket.read(&mut chunk).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..read]);
                    let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= head_end + 4 + length {
                        *counter.lock() += 1;
                        return;
                    }
                }
            });
        }
    });
    (base_url, received)
}

struct Harness {
    adapter: LocalOpenAiV1,
    recorder: Arc<Recorder>,
    launch: SessionLaunch,
    key: SessionKey,
}

fn session_key() -> SessionKey {
    SessionKey {
        agent_id: "agent-1".into(),
        harness_key: "local-v1".into(),
        provider_key: "local".into(),
        account_key: "acct".into(),
    }
}

async fn harness(config: LocalV1Config) -> Harness {
    let recorder = Arc::new(Recorder::default());
    let adapter = LocalOpenAiV1::new(config).with_observer(recorder.clone());
    let key = session_key();
    let binding = SessionBinding::fresh(Prepared::default());
    let launch = adapter
        .spawn(&key, &LaunchSpec::default(), &binding)
        .await
        .unwrap();
    assert_eq!(launch.session_bind_token, binding.session_bind_token);
    binding
        .check(adapter.runtime_class(), &launch)
        .expect("spawn echoes its binding");
    Harness {
        adapter,
        recorder,
        launch,
        key,
    }
}

fn config(base_url: &str) -> LocalV1Config {
    LocalV1Config {
        base_url: base_url.into(),
        model: "test-model".into(),
        request_timeout: Duration::from_secs(10),
        ..LocalV1Config::default()
    }
}

fn attempt(n: u32) -> TurnAttempt {
    TurnAttempt {
        intent_key: format!("intent-{n}"),
        turn_id: format!("turn-{n}"),
        turn_generation: 1,
    }
}

fn turn(n: u32, text: &str) -> TurnRequest {
    TurnRequest {
        attempt: attempt(n),
        thread_id: "thread".into(),
        text: text.into(),
        replay: None,
    }
}

#[tokio::test]
async fn streams_text_in_order_with_usage_and_settles_once() {
    let (base, server) = serve(vec![Script::Chunks(vec![
        delta("Hel"),
        delta("lo "),
        delta("world"),
        finish("stop"),
        usage(12, 3),
        done(),
    ])])
    .await;
    let h = harness(config(&base)).await;
    let request = turn(1, "say hi");
    let accepted = h.adapter.deliver_turn(&h.launch, &request).await.unwrap();
    assert!(!accepted.runtime_ack_id.is_empty());
    assert_eq!(h.recorder.settled("turn-1").await, TurnOutcome::Completed);
    assert_eq!(
        h.recorder.events(),
        vec![
            Event::Text("Hel".into()),
            Event::Text("lo ".into()),
            Event::Text("world".into()),
            Event::Settled("turn-1".into(), TurnOutcome::Completed),
        ]
    );
    let usage = h.recorder.usage.lock().clone();
    assert_eq!(usage.len(), 1);
    assert_eq!(
        (usage[0].context_tokens, usage[0].cumulative_input_tokens),
        (15, 12)
    );
    assert_eq!(usage[0].session, Some(session_key().sample_session(1)));
    let call = usage[0]
        .call
        .clone()
        .expect("local-v1 reports per-turn tokens");
    assert_eq!(
        (
            call.model_key.as_str(),
            call.uncached_input_tokens,
            call.output_tokens
        ),
        ("test-model", 12, 3)
    );
    let (_, body) = server.requests.lock()[0].clone();
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(
        body["messages"],
        json!([{"role":"user","content":"say hi"}])
    );
    assert_eq!(h.recorder.settled_count("turn-1"), 1);
}

#[tokio::test]
async fn assembles_interleaved_tool_calls_across_chunks() {
    let tool_chunk =
        |calls: Value| sse(json!({"choices":[{"index":0,"delta":{"tool_calls":calls}}]}));
    let (base, server) = serve(vec![
        Script::Chunks(vec![
            delta("Working. "),
            tool_chunk(json!([
                {"index":0,"id":"call_a","type":"function","function":{"name":"read_file","arguments":""}},
                {"index":1,"id":"call_b","type":"function","function":{"name":"write_file","arguments":""}}
            ])),
            tool_chunk(json!([{"index":0,"function":{"arguments":"{\"path\":"}}])),
            tool_chunk(json!([{"index":1,"function":{"arguments":"{\"path\":\"b\","}}])),
            tool_chunk(json!([{"index":0,"function":{"arguments":"\"a\"}"}}])),
            tool_chunk(json!([{"index":1,"function":{"arguments":"\"data\":\"x\"}"}}])),
            finish("tool_calls"),
            usage(20, 8),
            done(),
        ]),
        Script::Chunks(vec![delta("ok"), finish("stop"), done()]),
    ])
    .await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "do things"))
        .await
        .unwrap();
    assert_eq!(h.recorder.settled("turn-1").await, TurnOutcome::Completed);
    let events = h.recorder.events();
    assert_eq!(events[0], Event::Text("Working. ".into()));
    assert_eq!(
        events[1],
        Event::Tool(ToolCallEvent {
            id: "call_a".into(),
            name: "read_file".into(),
            arguments_json: r#"{"path":"a"}"#.into(),
        })
    );
    assert_eq!(
        events[2],
        Event::Tool(ToolCallEvent {
            id: "call_b".into(),
            name: "write_file".into(),
            arguments_json: r#"{"path":"b","data":"x"}"#.into(),
        })
    );
    assert_eq!(events.len(), 4);

    h.adapter
        .deliver_turn(&h.launch, &turn(2, "result: done"))
        .await
        .unwrap();
    assert_eq!(h.recorder.settled("turn-2").await, TurnOutcome::Completed);
    let (_, body) = server.requests.lock()[1].clone();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(
        (
            messages[2]["role"].clone(),
            messages[2]["tool_call_id"].clone()
        ),
        (json!("tool"), json!("call_a"))
    );
    assert_eq!(messages[3]["tool_call_id"], "call_b");
    assert_eq!(messages[4], json!({"role":"user","content":"result: done"}));
}

#[tokio::test]
async fn sends_bearer_only_when_configured() {
    let (base, server) = serve(vec![
        Script::Chunks(vec![delta("a"), finish("stop"), done()]),
        Script::Chunks(vec![delta("b"), finish("stop"), done()]),
    ])
    .await;
    let h = harness(LocalV1Config {
        api_key: Some(ApiKeySource::Secret(ApiKey::new("sk-test-123"))),
        ..config(&base)
    })
    .await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "x"))
        .await
        .unwrap();
    h.recorder.settled("turn-1").await;
    let anonymous = harness(config(&base)).await;
    anonymous
        .adapter
        .deliver_turn(&anonymous.launch, &turn(1, "x"))
        .await
        .unwrap();
    anonymous.recorder.settled("turn-1").await;
    let requests = server.requests.lock();
    assert_eq!(
        requests[0].0.get("authorization").unwrap(),
        "Bearer sk-test-123"
    );
    assert!(requests[1].0.get("authorization").is_none());
    assert!(!format!("{:?}", config(&base)).contains("sk-test"));
}

#[tokio::test]
async fn missing_env_api_key_refuses_the_launch() {
    let (base, server) = serve(vec![]).await;
    let adapter = LocalOpenAiV1::new(LocalV1Config {
        api_key: Some(ApiKeySource::Env("AKORT_LOCAL_V1_E2E_UNSET_KEY".into())),
        ..config(&base)
    });
    let binding = SessionBinding::fresh(Prepared::default());
    let err = adapter
        .spawn(&session_key(), &LaunchSpec::default(), &binding)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PoolError::LaunchRefused(message) if message.contains("AKORT_LOCAL_V1_E2E_UNSET_KEY")),
        "{err:?}"
    );
    assert!(server.requests.lock().is_empty());
}

#[tokio::test]
async fn cancel_mid_stream_settles_cancelled_once_and_drops_connection() {
    let (base, server) = serve(vec![Script::Hang(vec![delta("partial")])]).await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "long"))
        .await
        .unwrap();
    loop {
        let notified = h.recorder.changed.notified();
        if h.recorder.events().contains(&Event::Text("partial".into())) {
            break;
        }
        notified.await;
    }
    h.adapter.cancel_turn(&h.launch, &attempt(1)).await.unwrap();
    h.adapter.cancel_turn(&h.launch, &attempt(1)).await.unwrap();
    assert_eq!(h.recorder.settled("turn-1").await, TurnOutcome::Cancelled);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let notified = server.disconnected.notified();
            if *server.disconnects.lock() > 0 {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("server never saw the client disconnect");
    h.adapter.cancel_turn(&h.launch, &attempt(1)).await.unwrap();
    assert_eq!(h.recorder.settled_count("turn-1"), 1);
}

#[tokio::test]
async fn cancelled_partial_reply_precedes_the_next_turn_in_the_transcript() {
    let (base, server) = serve(vec![
        Script::Hang(vec![delta("partial")]),
        Script::Chunks(vec![delta("next"), finish("stop"), done()]),
    ])
    .await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "long"))
        .await
        .unwrap();
    loop {
        let notified = h.recorder.changed.notified();
        if h.recorder.events().contains(&Event::Text("partial".into())) {
            break;
        }
        notified.await;
    }
    h.adapter.cancel_turn(&h.launch, &attempt(1)).await.unwrap();
    let busy = h.adapter.deliver_turn(&h.launch, &turn(2, "after")).await;
    if let Err(err) = &busy {
        assert!(err.to_string().contains("busy"), "{err}");
    }
    h.recorder.settled("turn-1").await;
    let request = turn(2, "after");
    h.adapter.deliver_turn(&h.launch, &request).await.unwrap();
    h.recorder.settled("turn-2").await;
    let (_, body) = server.requests.lock()[1].clone();
    assert_eq!(
        body["messages"],
        json!([
            {"role":"user","content":"long"},
            {"role":"assistant","content":"partial"},
            {"role":"user","content":"after"},
        ])
    );
}

#[tokio::test]
async fn terminate_cancels_the_active_turn() {
    let (base, _server) = serve(vec![Script::Hang(vec![delta("p")])]).await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "long"))
        .await
        .unwrap();
    h.adapter.terminate(&h.launch).await.unwrap();
    assert_eq!(h.recorder.settled("turn-1").await, TurnOutcome::Cancelled);
    let err = h
        .adapter
        .deliver_turn(&h.launch, &turn(2, "again"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PoolError::TurnRejected(message) if message.contains("unknown")),
        "{err}"
    );
}

#[tokio::test]
async fn non_200_maps_to_classified_errors_without_touching_the_transcript() {
    let (base, server) = serve(vec![
        Script::Status(StatusCode::SERVICE_UNAVAILABLE, "model loading"),
        Script::Status(StatusCode::TOO_MANY_REQUESTS, "slow down"),
        Script::Status(StatusCode::UNAUTHORIZED, "bad key"),
        Script::Chunks(vec![delta("fine"), finish("stop"), done()]),
    ])
    .await;
    let h = harness(config(&base)).await;
    let request = turn(1, "hello");
    let unavailable = h
        .adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    let limited = h
        .adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    let denied = h
        .adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    for (err, detail) in [(&unavailable, "model loading"), (&limited, "slow down")] {
        let PoolError::Launch(message) = err else {
            panic!("unexpected error {err:?}");
        };
        assert!(message.contains(detail), "{message}");
    }
    let PoolError::TurnRejected(message) = &denied else {
        panic!("unexpected error {denied:?}");
    };
    assert!(message.contains("bad key"), "{message}");
    h.adapter.deliver_turn(&h.launch, &request).await.unwrap();
    h.recorder.settled("turn-1").await;
    let requests = server.requests.lock();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests[3].1["messages"],
        json!([{"role":"user","content":"hello"}])
    );
}

#[tokio::test]
async fn mid_stream_error_and_truncation_settle_failed() {
    let (base, _server) = serve(vec![
        Script::Chunks(vec![
            delta("a"),
            sse(json!({"error":{"message":"out of memory"}})),
        ]),
        Script::Chunks(vec![delta("b")]),
    ])
    .await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "x"))
        .await
        .unwrap();
    assert_eq!(
        h.recorder.settled("turn-1").await,
        TurnOutcome::Failed("out of memory".into())
    );
    h.adapter
        .deliver_turn(&h.launch, &turn(2, "y"))
        .await
        .unwrap();
    assert!(matches!(
        h.recorder.settled("turn-2").await,
        TurnOutcome::Failed(reason) if reason.contains("finish reason")
    ));
}

#[tokio::test]
async fn transcript_carries_over_and_redelivery_is_deduped() {
    let (base, server) = serve(vec![
        Script::Chunks(vec![delta("four"), finish("stop"), usage(5, 1), done()]),
        Script::Chunks(vec![delta("six"), finish("stop"), usage(14, 1), done()]),
        Script::Chunks(vec![delta("eight"), finish("stop"), done()]),
    ])
    .await;
    let h = harness(config(&base)).await;
    let first = turn(1, "2+2?");
    let accepted = h.adapter.deliver_turn(&h.launch, &first).await.unwrap();
    h.recorder.settled("turn-1").await;
    let redelivered = h.adapter.deliver_turn(&h.launch, &first).await.unwrap();
    assert_eq!(accepted, redelivered);
    assert_eq!(server.requests.lock().len(), 1);

    h.adapter
        .deliver_turn(&h.launch, &turn(2, "and +2?"))
        .await
        .unwrap();
    h.recorder.settled("turn-2").await;
    let (_, body) = server.requests.lock()[1].clone();
    assert_eq!(
        body["messages"],
        json!([
            {"role":"user","content":"2+2?"},
            {"role":"assistant","content":"four"},
            {"role":"user","content":"and +2?"},
        ])
    );
    let usage = h.recorder.usage.lock().clone();
    assert_eq!(usage[1].cumulative_input_tokens, 19);

    let binding = SessionBinding::fresh(Prepared::default());
    let resumed = h
        .adapter
        .resume(
            &h.key,
            &LaunchSpec::default(),
            &h.launch.external_session_id,
            &binding,
        )
        .await
        .unwrap();
    assert_eq!(resumed.external_session_id, h.launch.external_session_id);
    assert_eq!(resumed.session_bind_token, binding.session_bind_token);
    assert_eq!(h.recorder.settled_count("turn-2"), 1);
    let third = turn(3, "and again?");
    h.adapter.deliver_turn(&resumed, &third).await.unwrap();
    h.recorder.settled("turn-3").await;
    let (_, body) = server.requests.lock()[2].clone();
    assert_eq!(
        body["messages"].as_array().unwrap().len(),
        5,
        "resume of a resident session keeps its transcript"
    );
}

#[tokio::test]
async fn resume_of_unknown_session_is_primed_by_the_replay() {
    let (base, server) = serve(vec![Script::Chunks(vec![
        delta("k"),
        finish("stop"),
        done(),
    ])])
    .await;
    let h = harness(config(&base)).await;
    let binding = SessionBinding::fresh(Prepared::default());
    let resumed = h
        .adapter
        .resume(&h.key, &LaunchSpec::default(), "ghost-session", &binding)
        .await
        .unwrap();
    let mut request = turn(1, "continue");
    let message = |ordinal, role, text: &str| ReplayMessage {
        ordinal,
        role,
        text: text.into(),
    };
    request.replay = Some(HandoffReplay {
        packet_id: "pkt-9".into(),
        covered_from: 3,
        covered_to: 6,
        summary: Some("we are building a parser".into()),
        messages: vec![
            message(4, ReplayRole::Owner, "add tests"),
            message(5, ReplayRole::Agent, "on it"),
            message(6, ReplayRole::System, "budget notice"),
        ],
    });
    h.adapter.deliver_turn(&resumed, &request).await.unwrap();
    h.recorder.settled("turn-1").await;
    let (_, body) = server.requests.lock()[0].clone();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    let summary = messages[0]["content"].as_str().unwrap();
    assert!(
        summary.contains("we are building a parser") && summary.contains("3..=6"),
        "{summary}"
    );
    assert_eq!(
        messages[1..],
        [
            json!({"role":"user","content":"[owner] add tests"}),
            json!({"role":"assistant","content":"on it"}),
            json!({"role":"system","content":"budget notice"}),
            json!({"role":"user","content":"continue"}),
        ]
    );
}

#[tokio::test]
async fn reconcile_proves_acceptance_and_absence_but_not_after_a_restart() {
    let (base, _server) = serve(vec![Script::Chunks(vec![
        delta("a"),
        finish("stop"),
        done(),
    ])])
    .await;
    let h = harness(config(&base)).await;
    let accepted = h
        .adapter
        .deliver_turn(&h.launch, &turn(1, "x"))
        .await
        .unwrap();
    assert!(!accepted.runtime_ack_id.is_empty());
    h.recorder.settled("turn-1").await;
    assert_eq!(
        h.adapter.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::Accepted(accepted)
    );
    assert_eq!(
        h.adapter.reconcile_turn(&h.launch, "intent-2").await,
        TurnReconcile::NotExecuted
    );
    let restarted = LocalOpenAiV1::new(config(&base));
    assert!(matches!(
        restarted.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::Unknown(_)
    ));
}

#[tokio::test]
async fn failed_delivery_is_reconciled_as_not_executed() {
    let (base, _server) = serve(vec![Script::Status(StatusCode::BAD_GATEWAY, "down")]).await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "x"))
        .await
        .unwrap_err();
    assert_eq!(
        h.adapter.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::NotExecuted
    );
}

async fn assert_uncertain_and_never_resent(h: &Harness, requests: impl Fn() -> usize) {
    let request = turn(1, "x");
    h.adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    assert!(matches!(
        h.adapter.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::Unknown(_)
    ));
    let retry = h
        .adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    assert!(retry.to_string().contains("not resending"), "{retry}");
    assert_eq!(requests(), 1, "the retry must not POST again");
    assert!(matches!(
        h.adapter.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::Unknown(_)
    ));
    assert_eq!(
        h.adapter.reconcile_turn(&h.launch, "intent-2").await,
        TurnReconcile::NotExecuted
    );
}

#[tokio::test]
async fn connection_dropped_after_the_body_is_uncertain_and_never_resent() {
    let (base, received) = serve_dropping_after_body().await;
    let h = harness(config(&base)).await;
    assert_uncertain_and_never_resent(&h, || *received.lock() as usize).await;
}

#[tokio::test]
async fn header_timeout_is_uncertain_and_never_resent() {
    let (base, server) = serve(vec![Script::Stall]).await;
    let h = harness(LocalV1Config {
        request_timeout: Duration::from_millis(150),
        ..config(&base)
    })
    .await;
    assert_uncertain_and_never_resent(&h, || server.requests.lock().len()).await;
}

#[tokio::test]
async fn abandoned_delivery_is_uncertain() {
    let (base, server) = serve(vec![Script::Stall]).await;
    let h = harness(config(&base)).await;
    let request = turn(1, "x");
    tokio::select! {
        _ = h.adapter.deliver_turn(&h.launch, &request) => panic!("a stalled server cannot answer"),
        _ = server.arrived.notified() => {}
    }
    assert!(matches!(
        h.adapter.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::Unknown(_)
    ));
    h.adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    assert_eq!(server.requests.lock().len(), 1);
}

#[tokio::test]
async fn connect_refused_is_provably_not_executed_and_retryable() {
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let h = harness(config(&base)).await;
    let request = turn(1, "x");
    h.adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    assert_eq!(
        h.adapter.reconcile_turn(&h.launch, "intent-1").await,
        TurnReconcile::NotExecuted
    );
    let retry = h
        .adapter
        .deliver_turn(&h.launch, &request)
        .await
        .unwrap_err();
    assert!(!retry.to_string().contains("not resending"), "{retry}");
}

#[tokio::test]
async fn cancel_of_a_stale_attempt_is_ignored_and_observer_sees_the_accepted_attempt() {
    let gate = Arc::new(Notify::new());
    let (base, _server) = serve(vec![Script::Gated(
        vec![delta("a")],
        gate.clone(),
        vec![delta("b"), finish("stop"), done()],
    )])
    .await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "long"))
        .await
        .unwrap();
    let stale = TurnAttempt {
        turn_generation: 0,
        ..attempt(1)
    };
    h.adapter.cancel_turn(&h.launch, &stale).await.unwrap();
    h.adapter.cancel_turn(&h.launch, &attempt(2)).await.unwrap();
    gate.notify_one();
    assert_eq!(h.recorder.settled("turn-1").await, TurnOutcome::Completed);
    assert_eq!(
        h.recorder.events(),
        vec![
            Event::Text("a".into()),
            Event::Text("b".into()),
            Event::Settled("turn-1".into(), TurnOutcome::Completed),
        ]
    );
    let attempts = h.recorder.attempts.lock().clone();
    assert_eq!(attempts.len(), 3);
    assert!(attempts.iter().all(|a| *a == attempt(1)));
}

#[tokio::test]
async fn local_v1_has_no_reconnectable_host() {
    let adapter = LocalOpenAiV1::new(LocalV1Config::default());
    assert!(!adapter.reconnectable());
    let binding = SessionBinding::fresh(Prepared::default());
    assert_eq!(
        adapter
            .reattach(&session_key(), &binding)
            .await
            .unwrap_err(),
        ReattachRefused::NotReconnectable
    );
}

#[tokio::test]
async fn busy_session_rejects_a_second_turn_as_transient() {
    let (base, server) = serve(vec![Script::Hang(vec![delta("p")])]).await;
    let h = harness(config(&base)).await;
    h.adapter
        .deliver_turn(&h.launch, &turn(1, "a"))
        .await
        .unwrap();
    let err = h
        .adapter
        .deliver_turn(&h.launch, &turn(2, "b"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, PoolError::Launch(message) if message.contains("busy")),
        "{err}"
    );
    assert_eq!(server.requests.lock().len(), 1);
    h.adapter.cancel_turn(&h.launch, &attempt(1)).await.unwrap();
    h.recorder.settled("turn-1").await;
}

#[tokio::test]
async fn https_base_url_is_refused_at_spawn() {
    let adapter = LocalOpenAiV1::new(LocalV1Config {
        base_url: "https://example.invalid".into(),
        ..LocalV1Config::default()
    });
    let key = SessionKey {
        agent_id: "a".into(),
        harness_key: "local-v1".into(),
        provider_key: "p".into(),
        account_key: "k".into(),
    };
    assert!(matches!(
        adapter
            .spawn(
                &key,
                &LaunchSpec::default(),
                &SessionBinding::fresh(Prepared::default())
            )
            .await,
        Err(PoolError::LaunchRefused(_))
    ));
}
