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

fn open(cipher: &XChaCha20Poly1305, blob: &[u8]) -> Result<String, chacha20poly1305::Error> {
    let (nonce, ct) = blob.split_at(24);
    cipher
        .decrypt(XNonce::from_slice(nonce), ct)
        .map(|p| String::from_utf8(p).unwrap())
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
    assert_eq!(
        open(&b.cipher_with(&a), &seal(&key_ab, 0, "x")).unwrap(),
        "x",
        "both sides derive the same key"
    );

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
        assert_eq!(
            open(&b.cipher_with(&a), &ciphertext_of(&got)).unwrap(),
            marker
        );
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
        assert_eq!(open(&b.cipher_with(&a), &ciphertext_of(&got)).unwrap(), sdp);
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
    assert_eq!(
        open(&b.cipher_with(&a), &ciphertext_of(&got)).unwrap(),
        MARKERS[3]
    );

    let answer = format!("ice_answer {}", MARKERS[1]);
    let sealed = seal(&key_ab, next_counter(), &answer);
    let frame = signal_frame(&id_a, &id_b, "sess_2", "ice_answer", &sealed, ts);
    let (status, _) = call(relay(&frame), Some(&frame)).await;
    assert_eq!(status, 202);
    let got = next_relayed(&mut conn_b).await;
    assert_eq!(got, frame);
    seen.record("relay_signal", &got);
    assert_eq!(
        open(&b.cipher_with(&a), &ciphertext_of(&got)).unwrap(),
        answer
    );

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
    assert_eq!(
        open(&c.cipher_with(&a), &ciphertext_of(&got)).unwrap(),
        MARKERS[2]
    );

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
        open(&b.cipher_with(&a), &ciphertext_of(&offer_body)).unwrap(),
        offer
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

#[actix_web::test]
async fn tampered_ciphertext_relays_opaquely_and_fails_aead() {
    let mut scene = Scene::start(Config::default());
    let a = Peer::new(1);
    let b = Peer::new(2);
    let (id_a, id_b) = (a.node_id(), b.node_id());
    let key_a = a.cipher_with(&b);
    let key_b = b.cipher_with(&a);
    let (mut conn_a, _) = connect(&mut scene.srv, &a.signing, ENV).await;
    let (mut conn_b, _) = connect(&mut scene.srv, &b.signing, ENV).await;

    let sealed = seal(&key_a, 1, MARKERS[1]);
    let frame = data_frame(&id_a, &id_b, "s", &sealed, TEST_START_MS);
    send_json(&mut conn_a, &frame).await;
    let got = next_relayed(&mut conn_b).await;
    assert_eq!(
        open(&key_b, &ciphertext_of(&got)).unwrap(),
        MARKERS[1],
        "untampered control decrypts"
    );

    // Flip one byte in the nonce, the body and the tag in turn.
    for index in [3, 24, sealed.len() - 1] {
        let mut tampered = sealed.clone();
        tampered[index] ^= 0x01;
        let frame = data_frame(&id_a, &id_b, "s", &tampered, TEST_START_MS);
        send_json(&mut conn_a, &frame).await;
        let got = next_relayed(&mut conn_b).await;
        assert_eq!(got, frame, "server relays tampered bytes unchanged");
        assert_eq!(got["type"], "data");
        assert!(
            open(&key_b, &ciphertext_of(&got)).is_err(),
            "AEAD must reject a byte flipped at {index}"
        );
    }
    assert_eq!(
        open(&key_b, &sealed).unwrap(),
        MARKERS[1],
        "the original is still valid"
    );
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
