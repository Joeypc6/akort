//! `coordination_zero_knowledge`: the server relays, stores and delivers only opaque material.

mod common;

use actix_test::TestServer;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use common::*;
use coordination_server::build_app;
use coordination_server::config::Config;
use coordination_server::crypto;
use coordination_server::push::MemorySink;
use coordination_server::testing::{TestHarness, harness};
use coordination_server::wire::{PrivacyMode, WakeKind};
use ed25519_dalek::SigningKey;
use hkdf::Hkdf;
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::Arc;
use x25519_dalek::{PublicKey, StaticSecret};

const ENV: &str = "env_zk";
const ADMIN_TOKEN: &str = "admin-secret-token";
const MARKERS: [&str; 4] = [
    "fn secret_code()",
    "PROMPT: refactor auth",
    "/home/user/repo/src/main.rs",
    "sk-ant-oauth-REFRESH",
];

struct Peer {
    signing: SigningKey,
    secret: StaticSecret,
}

impl Peer {
    fn new(seed: u8) -> Self {
        Self {
            signing: signing_key(seed),
            secret: StaticSecret::from([seed.wrapping_mul(17).wrapping_add(3); 32]),
        }
    }

    fn node_id(&self) -> String {
        node_id(&self.signing)
    }

    fn cipher_with(&self, other: &Peer) -> XChaCha20Poly1305 {
        let shared = self.secret.diffie_hellman(&PublicKey::from(&other.secret));
        let mut okm = [0u8; 32];
        Hkdf::<Sha256>::new(Some(b"akort-zk-test-v1"), shared.as_bytes())
            .expand(b"session-key", &mut okm)
            .unwrap();
        XChaCha20Poly1305::new(Key::from_slice(&okm))
    }
}

/// `nonce(24) || ciphertext+tag`, with a caller-supplied counter as the nonce so runs are deterministic.
fn seal(cipher: &XChaCha20Poly1305, counter: u64, plaintext: &str) -> Vec<u8> {
    let mut nonce = [0u8; 24];
    nonce[16..].copy_from_slice(&counter.to_be_bytes());
    let mut blob = nonce.to_vec();
    blob.extend(
        cipher
            .encrypt(XNonce::from_slice(&nonce), plaintext.as_bytes())
            .unwrap(),
    );
    blob
}

fn ciphertext_of(frame: &Value) -> Vec<u8> {
    crypto::b64_decode(frame["ciphertext_b64"].as_str().unwrap()).unwrap()
}

/// Everything an observer of the server could ever see.
#[derive(Default)]
struct Observed(Vec<String>);

impl Observed {
    fn record(&mut self, label: &str, text: impl ToString) {
        self.0.push(format!("{label}: {}", text.to_string()));
    }

    fn assert_no_markers(&self) {
        assert!(!self.0.is_empty());
        for marker in MARKERS {
            let needles = [
                marker.to_owned(),
                URL_SAFE_NO_PAD.encode(marker),
                STANDARD.encode(marker),
                hex::encode(marker),
            ];
            for seen in &self.0 {
                for needle in &needles {
                    assert!(
                        !seen.contains(needle.as_str()),
                        "marker {marker:?} (as {needle:?}) leaked in {seen}"
                    );
                }
            }
        }
    }
}

struct Scene {
    h: TestHarness,
    srv: TestServer,
}

impl Scene {
    fn start(config: Config) -> Self {
        let h = harness(config);
        let state = h.state.clone();
        let srv = actix_test::start(move || build_app(state.clone()));
        Self { h, srv }
    }

    fn sink(&self) -> &Arc<MemorySink> {
        &self.h.sink
    }
}

async fn call(request: awc::ClientRequest, body: Option<&Value>) -> (u16, String) {
    let mut resp = match body {
        Some(body) => request.send_json(body).await,
        None => request.send().await,
    }
    .unwrap();
    let status = resp.status().as_u16();
    let text = String::from_utf8(resp.body().await.unwrap().to_vec()).unwrap();
    (status, text)
}

fn admin_get(srv: &TestServer, path: &str) -> awc::ClientRequest {
    srv.get(path)
        .insert_header(("Authorization", format!("Bearer {ADMIN_TOKEN}")))
}

fn admin_config() -> Config {
    Config {
        admin_token: Some(ADMIN_TOKEN.to_owned()),
        ..Config::default()
    }
}

async fn register_env(
    scene: &Scene,
    sender: &SigningKey,
    environment_id: &str,
    token: &str,
    mode: PrivacyMode,
) {
    let body = registration_json(sender, environment_id, token, mode, TEST_START_MS);
    let (status, text) = call(scene.srv.put("/v1/push/registrations"), Some(&body)).await;
    assert_eq!(status, 200, "{text}");
}

async fn wake(
    scene: &Scene,
    sender: &SigningKey,
    environment_id: &str,
    kind: WakeKind,
    nonce: &str,
) -> (u16, String) {
    let sig = wakeup_sig(sender, environment_id, kind, nonce);
    call(
        scene
            .srv
            .post("/v1/wakeups")
            .insert_header(("X-Akort-Sig", sig)),
        Some(&wakeup_json(environment_id, kind, nonce)),
    )
    .await
}

fn payload_keys(payload: &coordination_server::push::WakeupPayload) -> Vec<String> {
    let value = serde_json::to_value(payload).unwrap();
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

#[actix_web::test]
async fn server_observes_no_plaintext_marker_anywhere() {
    let mut scene = Scene::start(admin_config());
    let mut seen = Observed::default();
    let a = Peer::new(1);
    let b = Peer::new(2);
    let c = Peer::new(3);
    let (id_a, id_b, id_c) = (a.node_id(), b.node_id(), c.node_id());
    let key_ab = a.cipher_with(&b);

    let (mut conn_a, welcome_a) = connect(&mut scene.srv, &a.signing, ENV).await;
    let (mut conn_b, welcome_b) = connect(&mut scene.srv, &b.signing, ENV).await;
    seen.record("welcome_a", &welcome_a);
    seen.record("welcome_b", &welcome_b);

    let ts = TEST_START_MS;
    let mut counter = 0u64;
    let mut next_counter = || {
        counter += 1;
        counter
    };

    // WS data frames, one marker each, then WS signal frames carrying markers inside the opaque blob.
    for marker in MARKERS {
        let sealed = seal(&key_ab, next_counter(), marker);
        let frame = data_frame(&id_a, &id_b, "sess_1", &sealed, ts);
        send_json(&mut conn_a, &frame).await;
        let got = next_relayed(&mut conn_b).await;
        assert_eq!(got, frame, "relayed byte-for-byte, no fields added");
        seen.record("ws_data", &got);
    }
    for (kind, marker) in [
        ("ice_offer", MARKERS[0]),
        ("ice_candidate", MARKERS[2]),
        ("direct_upgraded", MARKERS[1]),
    ] {
        let sdp = format!("a=candidate:1 udp {marker}");
        let sealed = seal(&key_ab, next_counter(), &sdp);
        let frame = signal_frame(&id_a, &id_b, "sess_1", kind, &sealed, ts);
        send_json(&mut conn_a, &frame).await;
        let got = next_relayed(&mut conn_b).await;
        assert_eq!(got, frame);
        seen.record("ws_signal", &got);
    }

    // POST /v1/relay: a live data frame, a live ICE answer, then a queued one for an offline node.
    let sealed = seal(&key_ab, next_counter(), MARKERS[3]);
    let frame = data_frame(&id_a, &id_b, "sess_2", &sealed, ts);
    let relay = |frame: &Value| {
        scene
            .srv
            .post("/v1/relay")
            .insert_header(("X-Akort-Node-Pub", pub_b64(&a.signing)))
            .insert_header(("X-Akort-Node-Sig", relay_sig(&a.signing, frame)))
    };
    let (status, text) = call(relay(&frame), Some(&frame)).await;
    assert_eq!((status, text.as_str()), (202, r#"{"delivered":"live"}"#));
    seen.record("relay_resp", text);
    let got = next_relayed(&mut conn_b).await;
    assert_eq!(got, frame);
    seen.record("relay_data", &got);

    let answer = format!("ice_answer {}", MARKERS[1]);
    let sealed = seal(&key_ab, next_counter(), &answer);
    let frame = signal_frame(&id_a, &id_b, "sess_2", "ice_answer", &sealed, ts);
    let (status, _) = call(relay(&frame), Some(&frame)).await;
    assert_eq!(status, 202);
    let got = next_relayed(&mut conn_b).await;
    assert_eq!(got, frame);
    seen.record("relay_signal", &got);

    let key_ac = a.cipher_with(&c);
    let sealed = seal(&key_ac, next_counter(), MARKERS[2]);
    let frame = data_frame(&id_a, &id_c, "sess_3", &sealed, ts);
    let (status, text) = call(relay(&frame), Some(&frame)).await;
    assert_eq!((status, text.as_str()), (202, r#"{"delivered":"queued"}"#));
    let (mut conn_c, welcome_c) = connect(&mut scene.srv, &c.signing, ENV).await;
    assert_eq!(welcome_c["queued"], 1);
    seen.record("welcome_c", &welcome_c);
    let got = next_relayed(&mut conn_c).await;
    assert_eq!(got, frame);
    seen.record("mailbox_flush", &got);

    // Rendezvous: sealed offer in, the same opaque bytes out exactly once.
    let offer = format!(
        "{} {} {} {}",
        MARKERS[0], MARKERS[1], MARKERS[2], MARKERS[3]
    );
    let sealed = seal(&key_ab, next_counter(), &offer);
    let handle = "zk_handle_0123456789ab";
    let create = json!({
        "handle": handle,
        "ciphertext_b64": crypto::b64_encode(&sealed),
        "ttl_secs": 120,
    });
    let (status, text) = call(scene.srv.post("/v1/rendezvous"), Some(&create)).await;
    assert_eq!(status, 201, "{text}");
    seen.record("rendezvous_create", text);
    let (status, text) = call(scene.srv.get(format!("/v1/rendezvous/{handle}")), None).await;
    assert_eq!(status, 200, "{text}");
    seen.record("rendezvous_get", &text);
    let offer_body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        ciphertext_of(&offer_body),
        sealed,
        "the same opaque bytes out"
    );

    // Push + wakeups with the privacy-critical shape.
    let sender = signing_key(9);
    register_env(&scene, &sender, ENV, "tok-zk-1", PrivacyMode::Typed).await;
    register_env(&scene, &sender, ENV, "tok-zk-2", PrivacyMode::Typed).await;
    let (status, text) = wake(
        &scene,
        &sender,
        ENV,
        WakeKind::NeedsYou,
        "zk-nonce-0000000001",
    )
    .await;
    assert_eq!((status, text.as_str()), (202, r#"{"delivered":2}"#));
    let bad = json!({
        "environment_id": ENV,
        "wake_kind": "needs_you",
        "opaque_nonce": "zk-nonce-0000000002",
        "title": MARKERS[1],
        "prompt": MARKERS[0],
    });
    let sig = wakeup_sig(&sender, ENV, WakeKind::NeedsYou, "zk-nonce-0000000002");
    let (status, text) = call(
        scene
            .srv
            .post("/v1/wakeups")
            .insert_header(("X-Akort-Sig", sig)),
        Some(&bad),
    )
    .await;
    assert_eq!(
        (status, text.as_str()),
        (400, r#"{"error":"unknown_field"}"#)
    );
    seen.record("wakeup_rejection", text);
    for (target, payload) in scene.sink().deliveries() {
        assert_eq!(
            payload_keys(&payload),
            ["environment_id", "opaque_nonce", "wake_kind"]
        );
        seen.record("sink_payload", serde_json::to_string(&payload).unwrap());
        seen.record("sink_target", serde_json::to_string(&target).unwrap());
    }
    assert_eq!(scene.sink().deliveries().len(), 2);

    // Operator surfaces, after all traffic.
    let (status, text) = call(scene.srv.get("/metrics"), None).await;
    assert_eq!(status, 200);
    assert!(
        text.contains("akort_coord_tunnel_frames_total 10"),
        "{text}"
    );
    seen.record("metrics", text);
    let (status, text) = call(admin_get(&scene.srv, "/v1/admin/overview"), None).await;
    assert_eq!(status, 200);
    let overview: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(overview["zero_knowledge"], true);
    assert_eq!(overview["connected_nodes"], 3);
    seen.record("admin_overview", text);
    let (status, text) = call(admin_get(&scene.srv, "/v1/admin/environments"), None).await;
    assert_eq!(status, 200);
    assert!(text.contains(&id_a) && text.contains("sess_1"), "{text}");
    seen.record("admin_environments", text);
    let (_, text) = call(scene.srv.get("/healthz"), None).await;
    seen.record("healthz", text);

    seen.assert_no_markers();
    drop((conn_a, conn_b, conn_c));
}

/// Server-observable only: the relay forwards flipped bytes unchanged and never inspects them.
/// Whether a receiver's AEAD rejects them is proven end to end by the repo-level
/// `coordination_e2ee_wire` gate, not here.
#[actix_web::test]
async fn tampered_ciphertext_is_relayed_byte_identical() {
    let mut scene = Scene::start(Config::default());
    let a = Peer::new(1);
    let b = Peer::new(2);
    let (id_a, id_b) = (a.node_id(), b.node_id());
    let sealed = seal(&a.cipher_with(&b), 1, MARKERS[1]);
    let (mut conn_a, _) = connect(&mut scene.srv, &a.signing, ENV).await;
    let (mut conn_b, _) = connect(&mut scene.srv, &b.signing, ENV).await;

    for index in [3, 24, sealed.len() - 1] {
        let mut tampered = sealed.clone();
        tampered[index] ^= 0x01;
        let frame = data_frame(&id_a, &id_b, "s", &tampered, TEST_START_MS);
        send_json(&mut conn_a, &frame).await;
        let got = next_relayed(&mut conn_b).await;
        assert_eq!(got, frame, "server relays tampered bytes unchanged");
        assert_eq!(ciphertext_of(&got), tampered);
    }
}

#[actix_web::test]
async fn wake_kind_downgrades_to_generic_under_every_privacy_layer() {
    let scene = Scene::start(admin_config());
    let sender = signing_key(9);
    register_env(&scene, &sender, "env_typed", "tok-t", PrivacyMode::Typed).await;
    register_env(
        &scene,
        &sender,
        "env_generic",
        "tok-g",
        PrivacyMode::Generic,
    )
    .await;

    let mut n = 0;
    let mut nonce = || {
        n += 1;
        format!("wake-nonce-{n:010}")
    };
    let mut last_kind = async |scene: &Scene, env: &str, kind: WakeKind| {
        let (status, text) = wake(scene, &sender, env, kind, &nonce()).await;
        assert_eq!(status, 202, "{text}");
        let deliveries = scene.sink().deliveries();
        let (_, payload) = deliveries.last().unwrap().clone();
        assert_eq!(payload.environment_id, env);
        assert_eq!(
            payload_keys(&payload),
            ["environment_id", "opaque_nonce", "wake_kind"]
        );
        payload.wake_kind.as_str()
    };

    assert_eq!(
        last_kind(&scene, "env_typed", WakeKind::NeedsYou).await,
        "needs_you",
        "control: typed stays typed"
    );
    assert_eq!(
        last_kind(&scene, "env_typed", WakeKind::Generic).await,
        "generic",
        "request-level generic"
    );
    for kind in [WakeKind::NeedsYou, WakeKind::WaveDone, WakeKind::CiFailed] {
        assert_eq!(
            last_kind(&scene, "env_generic", kind).await,
            "generic",
            "env registration generic overrides {kind:?}"
        );
    }

    let policy = |mode: &str| json!({ "mode": mode });
    let (status, text) = call(
        scene
            .srv
            .put("/v1/admin/wake-policy")
            .insert_header(("Authorization", format!("Bearer {ADMIN_TOKEN}"))),
        Some(&policy("generic")),
    )
    .await;
    assert_eq!(
        (status, text.as_str()),
        (200, r#"{"wake_policy":"generic"}"#)
    );
    assert_eq!(
        last_kind(&scene, "env_typed", WakeKind::CiFailed).await,
        "generic",
        "server policy generic overrides a typed env"
    );
    let (status, _) = call(
        scene
            .srv
            .put("/v1/admin/wake-policy")
            .insert_header(("Authorization", format!("Bearer {ADMIN_TOKEN}"))),
        Some(&policy("typed")),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        last_kind(&scene, "env_typed", WakeKind::WaveDone).await,
        "wave_done",
        "policy is reversible"
    );
    assert_eq!(scene.sink().deliveries().len(), 7);

    let configured = Scene::start(Config {
        wake_policy: PrivacyMode::Generic,
        ..Config::default()
    });
    register_env(
        &configured,
        &sender,
        "env_typed",
        "tok-t",
        PrivacyMode::Typed,
    )
    .await;
    let (status, text) = wake(
        &configured,
        &sender,
        "env_typed",
        WakeKind::NeedsYou,
        "cfg-nonce-0000000001",
    )
    .await;
    assert_eq!(status, 202, "{text}");
    let deliveries = configured.sink().deliveries();
    assert_eq!(deliveries[0].1.wake_kind, WakeKind::Generic);
}

#[actix_web::test]
async fn wakeup_with_extra_fields_is_rejected_and_delivers_nothing() {
    let scene = Scene::start(Config::default());
    let sender = signing_key(9);
    register_env(&scene, &sender, ENV, "tok", PrivacyMode::Typed).await;
    let nonce = "extra-nonce-00000001";
    let sig = wakeup_sig(&sender, ENV, WakeKind::NeedsYou, nonce);

    for field in ["title", "prompt", "repo", "body"] {
        let mut body = wakeup_json(ENV, WakeKind::NeedsYou, nonce);
        body[field] = json!("PROMPT: refactor auth");
        let (status, text) = call(
            scene
                .srv
                .post("/v1/wakeups")
                .insert_header(("X-Akort-Sig", sig.clone())),
            Some(&body),
        )
        .await;
        assert_eq!(
            (status, text.as_str()),
            (400, r#"{"error":"unknown_field"}"#),
            "{field}"
        );
        assert!(scene.sink().deliveries().is_empty(), "{field} delivered");
    }

    let (status, _) = wake(&scene, &sender, ENV, WakeKind::NeedsYou, nonce).await;
    assert_eq!(status, 202, "a rejected request must not burn its nonce");
    assert_eq!(scene.sink().deliveries().len(), 1);
    let (status, text) = wake(&scene, &sender, ENV, WakeKind::NeedsYou, nonce).await;
    assert_eq!((status, text.as_str()), (409, r#"{"error":"replay"}"#));
    assert_eq!(scene.sink().deliveries().len(), 1);
}

fn namespace(env: &SigningKey) -> String {
    crypto::namespace_of(env.verifying_key().as_bytes())
}

fn enroll_json(env: &SigningKey, ns: &str, operator: &SigningKey, nonce: &str) -> Value {
    enroll_json_at(env, ns, operator, nonce, TEST_START_MS)
}

fn enroll_json_at(
    env: &SigningKey,
    ns: &str,
    operator: &SigningKey,
    nonce: &str,
    issued_at_ms: u64,
) -> Value {
    let operator_pub = pub_b64(operator);
    json!({
        "env_pub_b64": pub_b64(env),
        "operator_pub_b64": operator_pub,
        "issued_at_ms": issued_at_ms,
        "nonce_b64": nonce,
        "sig_b64": sign(env, &crypto::enroll_message_v2(ns, &operator_pub, issued_at_ms, nonce)),
    })
}

/// A validly signed enrollment outside the freshness window (zero, ancient, far future) is
/// rejected before any namespace exists, so the daemon keeps getting 403 and re-enrolls.
#[actix_web::test]
async fn v2_enrollment_outside_the_freshness_window_creates_nothing() {
    let scene = Scene::start(Config::default());
    let (origin, operator) = (signing_key(30), signing_key(31));
    let ns = namespace(&origin);
    let srv = &scene.srv;
    let enroll_path = format!("/v2/ns/{ns}/signers");
    let list_path = format!("/v2/ns/{ns}/revocations");
    let forbidden = (403, r#"{"error":"signer_not_enrolled"}"#.to_owned());

    for issued_at_ms in [
        0,
        1,
        TEST_START_MS - 5 * 60 * 1000 - 1,
        TEST_START_MS + 30_000 + 1,
        TEST_START_MS + 5 * 60 * 1000,
    ] {
        let body = enroll_json_at(&origin, &ns, &operator, "bm9uY2UtMQ", issued_at_ms);
        let (status, text) = call(srv.post(enroll_path.as_str()), Some(&body)).await;
        assert_eq!(
            (status, text.as_str()),
            (409, r#"{"error":"stale_enrollment"}"#),
            "{issued_at_ms}"
        );
        assert_eq!(call(srv.get(list_path.as_str()), None).await, forbidden);
    }

    let skewed = enroll_json_at(
        &origin,
        &ns,
        &operator,
        "bm9uY2UtMw",
        TEST_START_MS + 30_000,
    );
    assert_eq!(
        call(srv.post(enroll_path.as_str()), Some(&skewed)).await.0,
        200,
        "30s of clock skew into the future is tolerated"
    );
}

/// One client address may hold 16 live namespaces. The 17th gets its own 429 code, distinct from
/// the per-IP bucket's `rate_limited`, and creates nothing.
#[actix_web::test]
async fn v2_seventeenth_live_namespace_from_one_source_is_a_namespace_quota() {
    let scene = Scene::start(Config::default());
    let srv = &scene.srv;
    let operator = signing_key(40);
    for i in 0..16u8 {
        let origin = signing_key(50 + i);
        let ns = namespace(&origin);
        let enroll = enroll_json(&origin, &ns, &operator, "bm9uY2UtMQ");
        let (status, text) = call(srv.post(format!("/v2/ns/{ns}/signers")), Some(&enroll)).await;
        assert_eq!(status, 200, "{i}: {text}");
        let revocation = revocation_v2_json(&operator, &ns, "dev-1", "bm9uY2UtMg");
        let (status, text) = call(
            srv.post(format!("/v2/ns/{ns}/revocations")),
            Some(&revocation),
        )
        .await;
        assert_eq!(status, 202, "{i}: {text}");
        // Keeps the per-IP bucket (30 per minute) from answering instead of the quota.
        scene.h.clock.advance(4_000);
    }

    // Enrolling is free: only a namespace's first live envelope is charged to its source.
    let origin = signing_key(70);
    let ns = namespace(&origin);
    let enroll = enroll_json(&origin, &ns, &operator, "bm9uY2UtMQ");
    let (status, text) = call(srv.post(format!("/v2/ns/{ns}/signers")), Some(&enroll)).await;
    assert_eq!(status, 200, "{text}");
    let revocation = revocation_v2_json(&operator, &ns, "dev-1", "bm9uY2UtMg");
    let (status, text) = call(
        srv.post(format!("/v2/ns/{ns}/revocations")),
        Some(&revocation),
    )
    .await;
    assert_eq!(
        (status, text.as_str()),
        (429, r#"{"error":"namespace_quota"}"#)
    );
    let (status, text) = call(srv.get(format!("/v2/ns/{ns}/revocations")), None).await;
    assert_eq!((status, text.as_str()), (200, r#"{"revocations":[]}"#));
}

/// Sixteen abandoned enrollments from one address must not lock out the next origin there.
#[actix_web::test]
async fn v2_abandoned_enrollments_do_not_consume_the_namespace_quota() {
    let scene = Scene::start(Config::default());
    let srv = &scene.srv;
    let operator = signing_key(41);
    for i in 0..17u8 {
        let origin = signing_key(80 + i);
        let ns = namespace(&origin);
        let enroll = enroll_json(&origin, &ns, &operator, "bm9uY2UtMQ");
        let (status, text) = call(srv.post(format!("/v2/ns/{ns}/signers")), Some(&enroll)).await;
        assert_eq!(status, 200, "{i}: {text}");
        scene.h.clock.advance(4_000);
    }
    let origin = signing_key(99);
    let ns = namespace(&origin);
    let enroll = enroll_json(&origin, &ns, &operator, "bm9uY2UtMQ");
    assert_eq!(
        call(srv.post(format!("/v2/ns/{ns}/signers")), Some(&enroll))
            .await
            .0,
        200
    );
    let revocation = revocation_v2_json(&operator, &ns, "dev-1", "bm9uY2UtMg");
    let (status, text) = call(
        srv.post(format!("/v2/ns/{ns}/revocations")),
        Some(&revocation),
    )
    .await;
    assert_eq!(status, 202, "{text}");
}

fn revocation_v2_json(operator: &SigningKey, ns: &str, device_id: &str, nonce: &str) -> Value {
    let message = crypto::revocation_message_v2(ns, ENV, device_id, TEST_START_MS, nonce);
    json!({
        "environment_id": ENV,
        "device_id": device_id,
        "operator_pub_b64": pub_b64(operator),
        "issued_at_ms": TEST_START_MS,
        "nonce_b64": nonce,
        "signature_b64": sign(operator, &message),
    })
}

/// The attacker controls its own namespace and uses the victim's `environment_id`; nothing it
/// does reaches the victim's namespace, and legacy v1 neither sees nor feeds v2.
#[actix_web::test]
async fn v2_namespaces_isolate_an_attacker_using_the_same_environment_id() {
    let scene = Scene::start(Config::default());
    let (origin, operator, attacker) = (signing_key(20), signing_key(21), signing_key(22));
    let (ns, ns_x) = (namespace(&origin), namespace(&attacker));
    let srv = &scene.srv;
    let post =
        |path: String, body: Value| async move { call(srv.post(path.as_str()), Some(&body)).await };

    let enroll = post(
        format!("/v2/ns/{ns}/signers"),
        enroll_json(&origin, &ns, &operator, "bm9uY2UtMQ"),
    );
    assert_eq!(enroll.await, (200, r#"{"enrolled":true}"#.to_owned()));
    let squat = post(
        format!("/v2/ns/{ns}/signers"),
        enroll_json(&attacker, &ns, &attacker, "bm9uY2UtMg"),
    );
    assert_eq!(
        squat.await,
        (403, r#"{"error":"namespace_mismatch"}"#.to_owned())
    );
    let own = post(
        format!("/v2/ns/{ns_x}/signers"),
        enroll_json(&attacker, &ns_x, &attacker, "bm9uY2UtMw"),
    );
    assert_eq!(own.await.0, 200);

    let hostile = revocation_v2_json(&attacker, &ns_x, "dev-victim", "bm9uY2UtNA");
    assert_eq!(
        post(format!("/v2/ns/{ns_x}/revocations"), hostile.clone())
            .await
            .0,
        202
    );
    let (status, text) = post(format!("/v2/ns/{ns}/revocations"), hostile).await;
    assert_eq!(
        (status, text.as_str()),
        (400, r#"{"error":"bad_signature"}"#)
    );
    let unenrolled = revocation_v2_json(&attacker, &ns, "dev-victim", "bm9uY2UtNQ");
    let (status, text) = post(format!("/v2/ns/{ns}/revocations"), unenrolled).await;
    assert_eq!(
        (status, text.as_str()),
        (403, r#"{"error":"signer_not_enrolled"}"#)
    );

    let genuine = revocation_v2_json(&operator, &ns, "dev-lost", "bm9uY2UtNg");
    assert_eq!(
        post(format!("/v2/ns/{ns}/revocations"), genuine.clone())
            .await
            .0,
        202
    );
    let legacy = revocation_json(&attacker, ENV, "dev-victim", TEST_START_MS, "bm9uY2UtNw");
    assert_eq!(
        post("/v1/revocations".to_owned(), legacy.clone()).await.0,
        202
    );

    let list = |path: String| async move {
        let (status, text) = call(srv.get(path.as_str()), None).await;
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["revocations"].clone()
    };
    assert_eq!(
        list(format!("/v2/ns/{ns}/revocations")).await,
        json!([genuine])
    );
    let attacker_view = list(format!("/v2/ns/{ns_x}/revocations")).await;
    assert_eq!(attacker_view.as_array().unwrap().len(), 1);
    assert_ne!(attacker_view[0], genuine);
    assert_eq!(
        list(format!("/v1/revocations/{ENV}")).await,
        json!([legacy])
    );

    let unknown = namespace(&signing_key(23));
    let (status, text) = call(srv.get(format!("/v2/ns/{unknown}/revocations")), None).await;
    assert_eq!(
        (status, text.as_str()),
        (403, r#"{"error":"signer_not_enrolled"}"#)
    );
}

#[test]
fn leak_detector_catches_plain_base64_and_hex_markers() {
    for leaked in [
        MARKERS[1].to_owned(),
        URL_SAFE_NO_PAD.encode(MARKERS[3]),
        STANDARD.encode(MARKERS[0]),
        hex::encode(MARKERS[2]),
    ] {
        let mut seen = Observed::default();
        seen.record("probe", format!(r#"{{"x":"{leaked}"}}"#));
        let caught = std::panic::catch_unwind(|| seen.assert_no_markers());
        assert!(caught.is_err(), "{leaked} should be detected");
    }
}
