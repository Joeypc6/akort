//! Tunnel end-to-end over a real WebSocket server: ordering, replacement and the queue budget.

mod common;

use awc::ClientRequest;
use common::*;
use coordination_server::build_app;
use coordination_server::config::Config;
use coordination_server::crypto;
use coordination_server::testing::harness;
use coordination_server::tunnel::{CLOSE_REPLACED, MAX_QUEUE_BYTES_TOTAL};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ENV: &str = "env_tunnel";

async fn post_relay(
    request: ClientRequest,
    key: &ed25519_dalek::SigningKey,
    frame: &Value,
) -> (u16, Value) {
    let mut resp = request
        .insert_header(("X-Akort-Node-Pub", pub_b64(key)))
        .insert_header(("X-Akort-Node-Sig", relay_sig(key, frame)))
        .send_json(frame)
        .await
        .unwrap();
    let status = resp.status().as_u16();
    (status, resp.json::<Value>().await.unwrap())
}

#[actix_web::test]
async fn frames_queued_while_offline_arrive_in_order_on_reconnect() {
    let h = harness(Config::default());
    let state = h.state.clone();
    let mut srv = actix_test::start(move || build_app(state.clone()));
    let (a, b) = (signing_key(1), signing_key(2));
    let (id_a, id_b) = (node_id(&a), node_id(&b));

    let (mut conn_a, _) = connect(&mut srv, &a, ENV).await;
    let (mut conn_b, _) = connect(&mut srv, &b, ENV).await;
    futures_util::SinkExt::send(&mut conn_b, awc::ws::Message::Close(None))
        .await
        .unwrap();
    next_close(&mut conn_b).await;
    assert_eq!(
        h.state.tunnel.connected_nodes(),
        1,
        "the server unregisters before it closes"
    );

    for i in 0..5u8 {
        let frame = data_frame(&id_a, &id_b, "s1", &[i, 0xAA], TEST_START_MS);
        let (status, body) = post_relay(srv.post("/v1/relay"), &a, &frame).await;
        assert_eq!((status, body), (202, json!({ "delivered": "queued" })));
    }

    let (mut conn_b, welcome) = connect(&mut srv, &b, ENV).await;
    assert_eq!(welcome["queued"], 5);
    for i in 0..5u8 {
        let got = next_relayed(&mut conn_b).await;
        let bytes = crypto::b64_decode(got["ciphertext_b64"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, [i, 0xAA], "queued frame {i} out of order");
    }

    let live = data_frame(&id_a, &id_b, "s1", &[9, 0xBB], TEST_START_MS);
    send_json(&mut conn_a, &live).await;
    assert_eq!(
        next_relayed(&mut conn_b).await,
        live,
        "live frames follow the flush"
    );
}

#[actix_web::test]
async fn duplicate_connection_replaces_the_old_one() {
    let h = harness(Config::default());
    let state = h.state.clone();
    let mut srv = actix_test::start(move || build_app(state.clone()));
    let (a, b) = (signing_key(1), signing_key(2));
    let (id_a, id_b) = (node_id(&a), node_id(&b));

    let (mut conn_a, _) = connect(&mut srv, &a, ENV).await;
    let (mut old_b, _) = connect(&mut srv, &b, ENV).await;
    let (mut new_b, _) = connect(&mut srv, &b, ENV).await;

    assert_eq!(next_close(&mut old_b).await, Some(CLOSE_REPLACED));
    assert_eq!(h.state.tunnel.connected_nodes(), 2);

    let frame = data_frame(&id_a, &id_b, "s1", b"after-replace", TEST_START_MS);
    send_json(&mut conn_a, &frame).await;
    assert_eq!(next_relayed(&mut new_b).await, frame);

    let reply = data_frame(&id_b, &id_a, "s1", b"reply", TEST_START_MS);
    send_json(&mut new_b, &reply).await;
    assert_eq!(next_relayed(&mut conn_a).await, reply);
}

#[actix_web::test]
async fn queue_budget_exhaustion_is_capacity_and_does_not_kill_the_connection() {
    let h = harness(Config::default());
    let state = h.state.clone();
    let mut srv = actix_test::start(move || build_app(state.clone()));
    let (a, b) = (signing_key(1), signing_key(2));
    let (id_a, id_b) = (node_id(&a), node_id(&b));
    let offline = |i: u32| hex::encode(Sha256::digest(i.to_be_bytes()));
    let big = vec![0x5Au8; 1_048_576];

    let mut accepted = 0usize;
    let mut capacity_seen = false;
    for i in 0..80 {
        let frame = data_frame(&id_a, &offline(i), "s1", &big, TEST_START_MS);
        let (status, body) = post_relay(srv.post("/v1/relay"), &a, &frame).await;
        match status {
            202 => accepted += 1,
            503 => {
                assert_eq!(body, json!({ "error": "capacity" }));
                capacity_seen = true;
                break;
            }
            other => panic!("unexpected {other}: {body}"),
        }
    }
    assert!(
        capacity_seen,
        "the total queue budget must refuse eventually"
    );
    assert!(
        accepted * big.len() * 2 <= MAX_QUEUE_BYTES_TOTAL,
        "{accepted} frames exceed the budget"
    );
    assert!(accepted >= 20, "budget refused too early: {accepted}");

    let (mut conn_a, _) = connect(&mut srv, &a, ENV).await;
    let (mut conn_b, _) = connect(&mut srv, &b, ENV).await;
    let over_budget = data_frame(&id_a, &offline(1_000), "s1", &big, TEST_START_MS);
    for _ in 0..4 {
        send_json(&mut conn_a, &over_budget).await;
        assert_eq!(
            next_frame(&mut conn_a).await,
            json!({ "type": "error", "error": "capacity" })
        );
    }

    let live = data_frame(&id_a, &id_b, "s1", b"still-alive", TEST_START_MS);
    send_json(&mut conn_a, &live).await;
    assert_eq!(
        next_relayed(&mut conn_b).await,
        live,
        "capacity errors are not violations; the connection survives"
    );
}

#[actix_web::test]
async fn unacked_frames_are_redelivered_with_the_same_seq_after_disconnect_and_handoff() {
    let h = harness(Config::default());
    let state = h.state.clone();
    let mut srv = actix_test::start(move || build_app(state.clone()));
    let (a, b) = (signing_key(1), signing_key(2));
    let (id_a, id_b) = (node_id(&a), node_id(&b));

    let (mut conn_a, _) = connect(&mut srv, &a, ENV).await;
    let (mut conn_b, _) = connect(&mut srv, &b, ENV).await;
    let first = data_frame(&id_a, &id_b, "s1", b"first", TEST_START_MS);
    let second = data_frame(&id_a, &id_b, "s1", b"second", TEST_START_MS);
    send_json(&mut conn_a, &first).await;
    send_json(&mut conn_a, &second).await;
    let (seq_first, got) = next_unacked(&mut conn_b).await;
    assert_eq!(got, first);
    ack(&mut conn_b, seq_first).await;
    let (seq_second, got) = next_unacked(&mut conn_b).await;
    assert_eq!(got, second);
    assert!(seq_second > seq_first);

    // Disconnect before acking `second`: it is redelivered, never lost.
    futures_util::SinkExt::send(&mut conn_b, awc::ws::Message::Close(None))
        .await
        .unwrap();
    next_close(&mut conn_b).await;
    let (mut conn_b, welcome) = connect(&mut srv, &b, ENV).await;
    assert_eq!(welcome["queued"], 1, "the acked frame was freed");
    assert_eq!(
        next_unacked(&mut conn_b).await,
        (seq_second, second),
        "duplicate carries the same seq so the receiver can dedupe"
    );
    ack(&mut conn_b, seq_second).await;

    // Handoff to a replacing connection resends the in-flight frame as well.
    let third = data_frame(&id_a, &id_b, "s1", b"third", TEST_START_MS);
    send_json(&mut conn_a, &third).await;
    let (seq_third, got) = next_unacked(&mut conn_b).await;
    assert_eq!(got, third);
    let (mut new_b, welcome) = connect(&mut srv, &b, ENV).await;
    assert_eq!(next_close(&mut conn_b).await, Some(CLOSE_REPLACED));
    assert_eq!(welcome["queued"], 1);
    assert_eq!(next_unacked(&mut new_b).await, (seq_third, third));
    ack(&mut new_b, seq_third).await;

    let fourth = data_frame(&id_a, &id_b, "s1", b"fourth", TEST_START_MS);
    send_json(&mut conn_a, &fourth).await;
    let (seq_fourth, got) = next_unacked(&mut new_b).await;
    assert_eq!(got, fourth, "the ack freed `third`; it is not resent");
    assert!(seq_fourth > seq_third);
}

#[actix_web::test]
async fn welcome_carries_a_relay_instance_id_stable_per_process() {
    let (a, b) = (signing_key(1), signing_key(2));
    let mut ids = Vec::new();
    for _ in 0..2 {
        let h = harness(Config::default());
        let state = h.state.clone();
        let mut srv = actix_test::start(move || build_app(state.clone()));
        let (_conn_a, welcome_a) = connect(&mut srv, &a, ENV).await;
        let (_conn_b, welcome_b) = connect(&mut srv, &b, ENV).await;
        let (_again_a, again_a) = connect(&mut srv, &a, ENV).await;
        let id = welcome_a["relay_instance_id"].as_str().unwrap().to_owned();
        assert_eq!(crypto::b64_decode(&id).unwrap().len(), 16);
        assert_eq!(welcome_b["relay_instance_id"], id.as_str());
        assert_eq!(
            again_a["relay_instance_id"],
            id.as_str(),
            "stable across reconnects"
        );
        ids.push(id);
    }
    assert_ne!(ids[0], ids[1], "a restarted relay announces a new instance");
}
