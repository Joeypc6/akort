mod common;

use std::time::Duration;

use akort_daemon::fixture::ids;
use akort_daemon::v1;
use akort_daemon::v1::client_frame::Frame as Out;
use akort_daemon::v1::environment_service_client::EnvironmentServiceClient;
use akort_daemon::v1::event_stream_service_client::EventStreamServiceClient;
use akort_daemon::v1::mission_service_client::MissionServiceClient;
use akort_daemon::v1::plan_service_client::PlanServiceClient;
use akort_daemon::v1::pr_service_client::PrServiceClient;
use akort_daemon::v1::routing_service_client::RoutingServiceClient;
use akort_daemon::v1::search_service_client::SearchServiceClient;
use akort_daemon::v1::server_frame::Frame as In;
use akort_daemon::v1::tree_service_client::TreeServiceClient;
use common::*;
use tokio_stream::StreamExt;

fn window(page_size: u32, token: &str) -> Option<v1::Window> {
    Some(v1::Window {
        target: Some(local()),
        page: Some(v1::PageRequest {
            page_size,
            page_token: token.into(),
        }),
        ..Default::default()
    })
}

async fn next(inbound: &mut tonic::Streaming<v1::ServerFrame>) -> In {
    tokio::time::timeout(Duration::from_secs(10), inbound.next())
        .await
        .expect("frame within deadline")
        .expect("stream open")
        .expect("frame ok")
        .frame
        .expect("frame body")
}

fn queue(message: &str) -> v1::QueueRequest {
    v1::QueueRequest {
        meta: meta(entity(ids::AGENT_COORDINATOR), 0),
        message_ref: Some(v1::Ref {
            kind: "messages".into(),
            id: message.into(),
            ..Default::default()
        }),
    }
}

#[tokio::test]
async fn loopback_tonic_serves_unary_and_bidirectional_sync() {
    let dir = TestDir::new("grpc");
    let daemon = open_seeded(&dir, clock());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(akort_daemon::serve_with_shutdown(
        listener,
        daemon.clone(),
        async {
            let _ = stopped.await;
        },
    ));
    let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .expect("endpoint")
        .connect()
        .await
        .expect("connect");

    let mut tree = TreeServiceClient::new(channel.clone());
    let subtree = tree
        .list_subtree(v1::ListSubtreeRequest {
            window: window(50, ""),
            root_id: ids::AGENT_COORDINATOR.into(),
            min_depth: 0,
            max_depth: 1,
        })
        .await
        .expect("subtree")
        .into_inner();
    assert_eq!(subtree.rows.len(), 8, "Coordinator plus seven direct leads");
    assert_eq!(
        subtree.page.as_ref().and_then(|p| p.total_count_hint),
        Some(8)
    );
    let full = tree
        .list_subtree(v1::ListSubtreeRequest {
            window: window(500, ""),
            root_id: ids::AGENT_COORDINATOR.into(),
            min_depth: 0,
            max_depth: 0,
        })
        .await
        .expect("full tree")
        .into_inner();
    assert_eq!(full.rows.len(), 126);

    // Many small pages with opaque tokens; a token from another query is rejected.
    let mut routing = RoutingServiceClient::new(channel.clone());
    let mut token = String::new();
    let mut harnesses = Vec::new();
    loop {
        let page = routing
            .list_harnesses(v1::ListHarnessesRequest {
                window: window(5, &token),
            })
            .await
            .expect("harness page")
            .into_inner();
        assert!(page.rows.len() <= 5);
        harnesses.extend(page.rows.into_iter().map(|h| h.harness_key));
        let info = page.page.expect("page info");
        if !info.has_more {
            break;
        }
        token = info.next_page_token;
    }
    assert_eq!(harnesses.len(), 17);
    let wrong = MissionServiceClient::new(channel.clone())
        .list_missions(v1::ListMissionsRequest {
            window: window(5, &token_for_harness(&mut routing).await),
        })
        .await;
    assert_eq!(
        wrong.expect_err("foreign token").code(),
        tonic::Code::InvalidArgument
    );

    let capabilities = routing
        .list_capabilities(v1::ListCapabilitiesRequest {
            window: window(50, ""),
            harness_key: ids::HARNESS_LOCAL_V1.into(),
            model_key: Some(ids::MODEL_QWEN.into()),
            account_key: None,
            host_environment_id: None,
        })
        .await
        .expect("capabilities")
        .into_inner();
    assert_eq!(capabilities.rows.len(), 8);
    let pins = routing
        .list_pins(v1::ListPinsRequest {
            window: window(100, ""),
            account_key: Some(ids::ACCOUNT_NORTH.into()),
            agent_id: None,
        })
        .await
        .expect("pins")
        .into_inner();
    assert_eq!(pins.rows.len(), 8);

    let missions = MissionServiceClient::new(channel.clone())
        .list_missions(v1::ListMissionsRequest {
            window: window(50, ""),
        })
        .await
        .expect("missions")
        .into_inner();
    assert_eq!(missions.rows.len(), 4);
    let live = missions
        .rows
        .iter()
        .find(|m| m.r#ref.as_ref().is_some_and(|r| r.id == ids::MISSION_LIVE))
        .expect("live courier");
    assert_eq!(
        live.counts.as_ref().map(|c| (c.running, c.waiting)),
        Some((18, 6))
    );
    assert_eq!(live.request_count, 2);

    let hits = SearchServiceClient::new(channel.clone())
        .search(v1::SearchRequest {
            window: window(10, ""),
            query: "map view".into(),
            kinds: vec![],
            context: None,
        })
        .await
        .expect("search")
        .into_inner();
    assert_eq!(
        hits.rows.first().map(|h| h.label.as_str()),
        Some("Map view")
    );

    let gate = PlanServiceClient::new(channel.clone())
        .get_lane_gate(node(ids::NODE_MAP_VIEW))
        .await
        .expect("gate")
        .into_inner();
    assert!(!gate.eligible);
    assert_eq!(gate.head_sha, ids::HEAD_248);
    let blockers = MissionServiceClient::new(channel.clone())
        .list_blockers(v1::ListBlockersRequest {
            window: window(10, ""),
            blockers: gate.blockers_ref.clone(),
        })
        .await
        .expect("blockers")
        .into_inner();
    assert_eq!(blockers.rows.len() as u64, gate.blocker_count);
    let prs = PrServiceClient::new(channel.clone())
        .list_prs(v1::ListPrsRequest {
            window: window(10, ""),
        })
        .await
        .expect("prs")
        .into_inner();
    assert_eq!(prs.rows.len(), 4);
    let environments = EnvironmentServiceClient::new(channel.clone())
        .list_environments(v1::ListEnvironmentsRequest {
            window: window(10, ""),
        })
        .await
        .expect("environments")
        .into_inner();
    assert_eq!(environments.rows.len(), 5);

    // Bidirectional SyncEvents with two independent interests.
    let (outbound, rx) = tokio::sync::mpsc::channel::<v1::ClientFrame>(16);
    let response = EventStreamServiceClient::new(channel.clone())
        .sync_events(tokio_stream::wrappers::ReceiverStream::new(rx))
        .await
        .expect("sync");
    assert_eq!(
        response
            .metadata()
            .get("x-akort-stream-epoch")
            .and_then(|v| v.to_str().ok()),
        Some(daemon.stream_epoch())
    );
    let mut inbound = response.into_inner();
    let subscribe =
        |interest: &str, generation: u64, collection: &str, after: Option<u64>| v1::ClientFrame {
            frame: Some(Out::Subscribe(v1::SubscribeRequest {
                interest_id: interest.into(),
                generation,
                target: Some(local()),
                collection: collection.into(),
                filter: String::new(),
                after_cursor: after,
                stream_epoch: Some(daemon.stream_epoch().into()),
            })),
        };
    outbound
        .send(subscribe("queue", 1, "queue", None))
        .await
        .expect("subscribe");
    let snapshot = match next(&mut inbound).await {
        In::Ready(ready) => {
            assert_eq!((ready.interest_id.as_str(), ready.generation), ("queue", 1));
            ready.snapshot_cursor
        }
        other => panic!("expected SubscribeReady, got {other:?}"),
    };
    assert_eq!(snapshot, daemon.head());
    assert!(matches!(next(&mut inbound).await, In::CaughtUp(c) if c.cursor == snapshot));

    // Unary command over gRPC, its durable receipt replay and lookup.
    let mut mission_client = MissionServiceClient::new(channel.clone());
    let request = queue("Check the offline state too.");
    let receipt = mission_client
        .queue(request.clone())
        .await
        .expect("queue")
        .into_inner();
    assert_accepted(&receipt);
    let replay = mission_client
        .queue(request.clone())
        .await
        .expect("replay")
        .into_inner();
    assert_eq!(replay, receipt);
    let lookup = mission_client
        .get_receipt(v1::ReceiptQuery {
            environment_id: ids::ENV_LOCAL.into(),
            device_id: "desktop".into(),
            client_request_id: receipt.client_request_id.clone(),
        })
        .await
        .expect("lookup")
        .into_inner();
    assert_eq!(
        lookup.lookup,
        Some(v1::receipt_lookup::Lookup::Receipt(receipt.clone()))
    );

    let delta_cursor = match next(&mut inbound).await {
        In::Delta(delta) => {
            assert_eq!((delta.interest_id.as_str(), delta.generation), ("queue", 1));
            assert!(delta.cursor > snapshot);
            assert!(matches!(
                delta.event.as_ref().and_then(|e| e.change.as_ref()),
                Some(v1::event::Change::QueueItem(_))
            ));
            delta.cursor
        }
        other => panic!("expected DeltaFrame, got {other:?}"),
    };
    let committed = receipt.committed_at.as_ref().expect("cursor").cursor;
    assert!(matches!(next(&mut inbound).await, In::CaughtUp(c) if c.cursor == committed));
    outbound
        .send(v1::ClientFrame {
            frame: Some(Out::Ack(v1::AckFrame {
                cursor: committed,
                interest_id: "queue".into(),
                generation: 1,
            })),
        })
        .await
        .expect("ack");

    // A second interest resumes from its own durable cursor and replays the committed delta.
    outbound
        .send(subscribe("replay", 1, "queue", Some(snapshot)))
        .await
        .expect("resume");
    assert!(
        matches!(next(&mut inbound).await, In::Ready(r) if r.interest_id == "replay" && r.snapshot_cursor == snapshot)
    );
    assert!(
        matches!(next(&mut inbound).await, In::Delta(d) if d.interest_id == "replay" && d.cursor == delta_cursor)
    );
    assert!(
        matches!(next(&mut inbound).await, In::CaughtUp(c) if c.interest_id == "replay" && c.cursor == committed)
    );

    // Retire generation 1 of "queue"; only "replay" observes the next commit.
    outbound
        .send(v1::ClientFrame {
            frame: Some(Out::Close(v1::Close {
                interest_id: "queue".into(),
                generation: 1,
            })),
        })
        .await
        .expect("close");
    let second = mission_client
        .queue(queue("Re-run replay"))
        .await
        .expect("queue 2")
        .into_inner();
    assert_accepted(&second);
    let mut seen = Vec::new();
    loop {
        match next(&mut inbound).await {
            In::Delta(delta) => seen.push(delta.interest_id),
            In::CaughtUp(caught)
                if caught.cursor == second.committed_at.as_ref().expect("cursor").cursor =>
            {
                assert_eq!(caught.interest_id, "replay");
                break;
            }
            In::CaughtUp(_) => {}
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert_eq!(seen, ["replay"]);

    drop(outbound);
    drop(inbound);
    let _ = stop.send(());
    server.await.expect("join").expect("serve");
    shutdown(daemon);
}

async fn token_for_harness(
    routing: &mut RoutingServiceClient<tonic::transport::Channel>,
) -> String {
    routing
        .list_harnesses(v1::ListHarnessesRequest {
            window: window(5, ""),
        })
        .await
        .expect("harnesses")
        .into_inner()
        .page
        .expect("page")
        .next_page_token
}

fn with_device<T>(value: T, device: &str, credential: Option<&str>) -> tonic::Request<T> {
    let mut request = tonic::Request::new(value);
    request.metadata_mut().insert(
        akort_daemon::server::DEVICE_HEADER,
        device.parse().expect("header"),
    );
    if let Some(credential) = credential {
        request.metadata_mut().insert(
            akort_daemon::server::CREDENTIAL_HEADER,
            credential.parse().expect("header"),
        );
    }
    request
}

fn list_missions_request() -> v1::ListMissionsRequest {
    v1::ListMissionsRequest {
        window: window(10, ""),
    }
}

fn phone_stream_request(
    device: &str,
    credential: Option<&str>,
) -> (
    tokio::sync::mpsc::Sender<v1::ClientFrame>,
    tonic::Request<tokio_stream::wrappers::ReceiverStream<v1::ClientFrame>>,
) {
    let (tx, rx) = tokio::sync::mpsc::channel::<v1::ClientFrame>(8);
    let request = with_device(
        tokio_stream::wrappers::ReceiverStream::new(rx),
        device,
        credential,
    );
    (tx, request)
}

#[tokio::test]
async fn paired_devices_need_verified_credentials_on_unary_and_sync_events() {
    let dir = TestDir::new("auth-revoke");
    let daemon = open_seeded(&dir, clock());
    let phone = ids::DEVICE_PHONE;
    let valid = Some(ids::DEVICE_PHONE_CREDENTIAL);
    assert_eq!(
        daemon
            .authenticate(None, None, None, false)
            .expect_err("non-loopback without credentials")
            .code(),
        tonic::Code::Unauthenticated
    );
    assert_eq!(
        daemon
            .authenticate(None, Some("desktop-local"), None, false)
            .expect_err("non-loopback claiming trusted local")
            .code(),
        tonic::Code::Unauthenticated
    );
    assert_eq!(
        daemon
            .authenticate(None, Some(phone), None, true)
            .expect_err("loopback does not vouch for a paired device")
            .code(),
        tonic::Code::Unauthenticated
    );
    let authenticated = daemon
        .authenticate(None, Some(phone), valid, false)
        .expect("remote phone with its credential");
    assert_eq!(authenticated.device, phone);
    assert_eq!(authenticated.principal, "principal-owner");

    let strict_dir = TestDir::new("auth-strict");
    let strict_daemon = akort_daemon::AkortDaemon::open(
        akort_daemon::DaemonConfig::new(strict_dir.path())
            .with_clock(clock())
            .with_atlas_seed()
            .with_trusted_local_device(None),
    )
    .expect("open strict daemon");
    assert_eq!(
        strict_daemon
            .authenticate(None, None, None, true)
            .expect_err("disabled trusted local requires credentials")
            .code(),
        tonic::Code::Unauthenticated
    );
    shutdown(strict_daemon);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(akort_daemon::serve_with_shutdown(
        listener,
        daemon.clone(),
        async {
            let _ = stopped.await;
        },
    ));
    let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .expect("endpoint")
        .connect()
        .await
        .expect("connect");
    let mut missions = MissionServiceClient::new(channel.clone());
    let mut streams = EventStreamServiceClient::new(channel.clone());

    let unknown_unary = missions
        .list_missions(with_device(list_missions_request(), "device-unknown", None))
        .await
        .expect_err("unknown device rejected on unary");
    assert_eq!(unknown_unary.code(), tonic::Code::Unauthenticated);
    let (_unknown_tx, unknown_request) = phone_stream_request("device-unknown", None);
    let unknown_stream = streams
        .sync_events(unknown_request)
        .await
        .expect_err("unknown device rejected on sync_events");
    assert_eq!(unknown_stream.code(), tonic::Code::Unauthenticated);

    // (a) the device ID alone is not a credential.
    let bare_unary = missions
        .list_missions(with_device(list_missions_request(), phone, None))
        .await
        .expect_err("paired phone without credential rejected");
    assert_eq!(bare_unary.code(), tonic::Code::Unauthenticated);
    let (_bare_tx, bare_request) = phone_stream_request(phone, None);
    let bare_stream = streams
        .sync_events(bare_request)
        .await
        .expect_err("paired phone stream without credential rejected");
    assert_eq!(bare_stream.code(), tonic::Code::Unauthenticated);

    // (b) a wrong credential is rejected on both paths.
    let wrong = Some("atlas-credential-device-pixel");
    let wrong_unary = missions
        .list_missions(with_device(list_missions_request(), phone, wrong))
        .await
        .expect_err("wrong credential rejected");
    assert_eq!(wrong_unary.code(), tonic::Code::Unauthenticated);
    let (_wrong_tx, wrong_request) = phone_stream_request(phone, wrong);
    let wrong_stream = streams
        .sync_events(wrong_request)
        .await
        .expect_err("wrong credential rejected on sync_events");
    assert_eq!(wrong_stream.code(), tonic::Code::Unauthenticated);

    // (c) the paired credential succeeds; commands are stamped with the authenticated device only.
    missions
        .list_missions(with_device(list_missions_request(), phone, valid))
        .await
        .expect("paired phone with credential allowed");
    let mut own = queue("phone-own");
    own.meta.as_mut().expect("meta").device_id = phone.into();
    missions
        .queue(with_device(own, phone, valid))
        .await
        .expect("command naming its own device");
    let mut spoofed = queue("phone-spoof");
    spoofed.meta.as_mut().expect("meta").device_id = "device-pixel".into();
    let spoof = missions
        .queue(with_device(spoofed, phone, valid))
        .await
        .expect_err("meta.device_id must match the authenticated device");
    assert_eq!(spoof.code(), tonic::Code::PermissionDenied);
    let mut local_spoof = queue("local-spoof");
    local_spoof.meta.as_mut().expect("meta").device_id = phone.into();
    let local_spoofed = missions
        .queue(local_spoof)
        .await
        .expect_err("trusted local cannot claim a paired device");
    assert_eq!(local_spoofed.code(), tonic::Code::PermissionDenied);

    let (phone_tx, phone_request) = phone_stream_request(phone, valid);
    let mut phone_stream = streams
        .sync_events(phone_request)
        .await
        .expect("paired phone stream")
        .into_inner();
    phone_tx
        .send(v1::ClientFrame {
            frame: Some(Out::Subscribe(v1::SubscribeRequest {
                interest_id: "phone-queue".into(),
                generation: 1,
                target: Some(local()),
                collection: "queue".into(),
                filter: String::new(),
                after_cursor: None,
                stream_epoch: Some(daemon.stream_epoch().into()),
            })),
        })
        .await
        .expect("subscribe");
    assert!(matches!(next(&mut phone_stream).await, In::Ready(_)));
    assert!(matches!(next(&mut phone_stream).await, In::CaughtUp(_)));

    // (d) revocation rejects unary calls and terminates the open stream at once.
    let revoked = EnvironmentServiceClient::new(channel.clone())
        .revoke_device(v1::RevokeDeviceRequest {
            meta: meta(local(), 0),
            device_id: phone.into(),
        })
        .await
        .expect("revoke device")
        .into_inner();
    assert_accepted(&revoked);

    let terminated = tokio::time::timeout(Duration::from_secs(5), phone_stream.next())
        .await
        .expect("stream terminated promptly")
        .expect("status frame")
        .expect_err("revoked stream terminates with permission_denied");
    assert_eq!(terminated.code(), tonic::Code::PermissionDenied);
    assert!(terminated.message().contains("device revoked"));

    let unary_after = missions
        .list_missions(with_device(list_missions_request(), phone, valid))
        .await
        .expect_err("revoked device rejected on unary list");
    assert_eq!(unary_after.code(), tonic::Code::PermissionDenied);

    let mut bad_cmd = queue("blocked");
    bad_cmd.meta.as_mut().expect("meta").device_id = phone.into();
    let cmd_after = missions
        .queue(with_device(bad_cmd, phone, valid))
        .await
        .expect_err("revoked device rejected on unary command");
    assert_eq!(cmd_after.code(), tonic::Code::PermissionDenied);

    let (_new_tx, new_request) = phone_stream_request(phone, valid);
    let stream_after = streams
        .sync_events(new_request)
        .await
        .expect_err("revoked device rejected on new sync_events");
    assert_eq!(stream_after.code(), tonic::Code::PermissionDenied);

    drop(phone_tx);
    drop(phone_stream);
    let _ = stop.send(());
    server.await.expect("join").expect("serve");
    shutdown(daemon);
}

#[tokio::test]
async fn sync_events_filters_deltas_by_interest_target() {
    let dir = TestDir::new("stream-target");
    let daemon = open_seeded(&dir, clock());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(akort_daemon::serve_with_shutdown(
        listener,
        daemon.clone(),
        async {
            let _ = stopped.await;
        },
    ));
    let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .expect("endpoint")
        .connect()
        .await
        .expect("connect");

    let (outbound, rx) = tokio::sync::mpsc::channel::<v1::ClientFrame>(16);
    let mut inbound = EventStreamServiceClient::new(channel.clone())
        .sync_events(tokio_stream::wrappers::ReceiverStream::new(rx))
        .await
        .expect("sync")
        .into_inner();

    outbound
        .send(v1::ClientFrame {
            frame: Some(Out::Subscribe(v1::SubscribeRequest {
                interest_id: "live-agents".into(),
                generation: 1,
                target: Some(v1::Target {
                    mission_id: Some(ids::MISSION_LIVE.into()),
                    ..local()
                }),
                collection: "agents".into(),
                filter: String::new(),
                after_cursor: None,
                stream_epoch: Some(daemon.stream_epoch().into()),
            })),
        })
        .await
        .expect("sub live");
    assert!(matches!(next(&mut inbound).await, In::Ready(_)));
    assert!(matches!(next(&mut inbound).await, In::CaughtUp(_)));

    outbound
        .send(v1::ClientFrame {
            frame: Some(Out::Subscribe(v1::SubscribeRequest {
                interest_id: "coord-queue".into(),
                generation: 1,
                target: Some(v1::Target {
                    thread_id: Some(ids::THREAD_COORDINATOR.into()),
                    ..local()
                }),
                collection: "queue".into(),
                filter: String::new(),
                after_cursor: None,
                stream_epoch: Some(daemon.stream_epoch().into()),
            })),
        })
        .await
        .expect("sub queue");
    assert!(matches!(next(&mut inbound).await, In::Ready(_)));
    assert!(matches!(next(&mut inbound).await, In::CaughtUp(_)));

    let mut tree = TreeServiceClient::new(channel.clone());
    let mut mission_client = MissionServiceClient::new(channel.clone());

    let unrelated_stop = tree
        .stop_agent(v1::StopAgentRequest {
            meta: meta(entity("agent-sr-1"), 0),
            turn_id: String::new(),
        })
        .await
        .expect("stop unrelated")
        .into_inner();
    assert_accepted(&unrelated_stop);
    let unrelated_queue = mission_client
        .queue(v1::QueueRequest {
            meta: meta(entity("agent-sr-1"), 0),
            message_ref: Some(v1::Ref {
                kind: "messages".into(),
                id: "other-mission".into(),
                ..Default::default()
            }),
        })
        .await
        .expect("queue unrelated")
        .into_inner();
    assert_accepted(&unrelated_queue);

    let live_stop = tree
        .stop_agent(v1::StopAgentRequest {
            meta: meta(entity("agent-w001"), 0),
            turn_id: String::new(),
        })
        .await
        .expect("stop live")
        .into_inner();
    assert_accepted(&live_stop);
    let coord_queue = mission_client
        .queue(queue("coord-message"))
        .await
        .expect("queue coord")
        .into_inner();
    assert_accepted(&coord_queue);
    let target_cursor = coord_queue.committed_at.expect("cursor").cursor;

    let mut agent_deltas = Vec::new();
    let mut queue_deltas = Vec::new();
    loop {
        match next(&mut inbound).await {
            In::Delta(d) => match d.event.and_then(|e| e.change) {
                Some(v1::event::Change::Agent(a)) => {
                    agent_deltas.push((d.interest_id, a.r#ref.expect("ref").id));
                }
                Some(v1::event::Change::QueueItem(q)) => {
                    queue_deltas.push((d.interest_id, q.thread_id));
                }
                _ => {}
            },
            In::CaughtUp(c) if c.interest_id == "coord-queue" && c.cursor >= target_cursor => {
                break;
            }
            In::CaughtUp(_) => {}
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert_eq!(agent_deltas, [("live-agents".into(), "agent-w001".into())]);
    assert_eq!(
        queue_deltas,
        [("coord-queue".into(), ids::THREAD_COORDINATOR.into())]
    );

    drop(outbound);
    drop(inbound);
    let _ = stop.send(());
    server.await.expect("join").expect("serve");
    shutdown(daemon);
}

#[test]
fn paging_enforces_byte_budget_on_first_row() {
    let cut = akort_daemon::paging::ReadCut {
        env: ids::ENV_LOCAL.into(),
        epoch: "epoch-test".into(),
        head: 10,
    };
    let oversized = v1::TranscriptItem {
        r#ref: Some(v1::Ref {
            kind: "transcript".into(),
            id: "ti-oversized".into(),
            revision: 1,
            environment_id: ids::ENV_LOCAL.into(),
        }),
        thread_id: ids::THREAD_COORDINATOR.into(),
        turn_id: "turn-1".into(),
        ordinal: 1,
        body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
            author_id: "owner".into(),
            text: "x".repeat(akort_daemon::paging::MAX_PAGE_BYTES + 128),
            continuation_ref: None,
        })),
        ..Default::default()
    };
    let err = akort_daemon::paging::page(
        &cut,
        None,
        "transcript:test",
        vec![("001".into(), &oversized)],
    )
    .expect_err("oversized first row must fail");
    assert_eq!(err.code(), tonic::Code::ResourceExhausted);

    let small = v1::TranscriptItem {
        r#ref: Some(v1::Ref {
            kind: "transcript".into(),
            id: "ti-small".into(),
            revision: 1,
            environment_id: ids::ENV_LOCAL.into(),
        }),
        thread_id: ids::THREAD_COORDINATOR.into(),
        turn_id: "turn-1".into(),
        ordinal: 1,
        body: Some(v1::transcript_item::Body::Text(v1::TextSegment {
            author_id: "owner".into(),
            text: "fits".into(),
            continuation_ref: None,
        })),
        ..Default::default()
    };
    let (page1, info1) = akort_daemon::paging::page(
        &cut,
        None,
        "transcript:test",
        vec![("001".into(), &small), ("002".into(), &oversized)],
    )
    .expect("first page returns small row");
    assert_eq!(page1.len(), 1);
    assert!(info1.has_more);
    let page2_err = akort_daemon::paging::page(
        &cut,
        Some(&v1::Window {
            page: Some(v1::PageRequest {
                page_size: 10,
                page_token: info1.next_page_token,
            }),
            ..Default::default()
        }),
        "transcript:test",
        vec![("001".into(), &small), ("002".into(), &oversized)],
    )
    .expect_err("second page fails on oversized first row");
    assert_eq!(page2_err.code(), tonic::Code::ResourceExhausted);
}

type Frames = akort_daemon::stream::Outbound;

async fn next_local(frames: &mut Frames) -> In {
    tokio::time::timeout(Duration::from_secs(10), frames.next())
        .await
        .expect("frame within deadline")
        .expect("stream open")
        .expect("frame ok")
        .frame
        .expect("frame body")
}

fn open_interest(
    daemon: &std::sync::Arc<akort_daemon::AkortDaemon>,
    thread: &str,
    after_cursor: Option<u64>,
) -> (
    tokio::sync::mpsc::Sender<Result<v1::ClientFrame, tonic::Status>>,
    Frames,
) {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<v1::ClientFrame, tonic::Status>>(4);
    let frames = akort_daemon::stream::sync_events(
        daemon.clone(),
        owner(),
        tokio_stream::wrappers::ReceiverStream::new(rx),
    );
    tx.try_send(Ok(v1::ClientFrame {
        frame: Some(Out::Subscribe(v1::SubscribeRequest {
            interest_id: format!("thread:{thread}"),
            generation: 1,
            target: Some(v1::Target {
                thread_id: Some(thread.into()),
                ..local()
            }),
            collection: String::new(),
            filter: String::new(),
            after_cursor,
            stream_epoch: Some(daemon.stream_epoch().into()),
        })),
    }))
    .expect("subscribe");
    (tx, frames)
}

/// Deltas delivered up to the `CaughtUp` frame at `head`, as (kind, id, deleted).
async fn deltas_until(frames: &mut Frames, head: u64) -> Vec<(String, String, bool)> {
    let mut seen = Vec::new();
    loop {
        match next_local(frames).await {
            In::Delta(delta) => {
                let change = delta.event.and_then(|e| e.change).expect("change");
                let (kind, id) = akort_daemon::storage::change_identity(&change);
                seen.push((kind, id, matches!(change, v1::event::Change::Deleted(_))));
            }
            In::CaughtUp(caught) if caught.cursor >= head => return seen,
            _ => {}
        }
    }
}

#[tokio::test]
async fn deleted_queue_and_transcript_rows_reach_only_their_threads_live_and_on_replay() {
    let dir = TestDir::new("stream-delete-scope");
    let daemon = open_seeded(&dir, clock());
    let other_thread = daemon
        .read(|s| {
            s.get::<v1::Agent>(ids::AGENT_CLIENT)
                .map(|a| a.thread_id.clone())
        })
        .expect("client thread");
    assert_ne!(other_thread, ids::THREAD_COORDINATOR);
    let transcript_id = daemon
        .read(|s| {
            s.tables
                .transcript
                .iter()
                .find(|(_, item)| item.thread_id == ids::THREAD_COORDINATOR)
                .map(|(id, _)| id.clone())
        })
        .expect("coordinator transcript item");
    let start = daemon.head();

    let (_coord_tx, mut coord) = open_interest(&daemon, ids::THREAD_COORDINATOR, None);
    let (_other_tx, mut other) = open_interest(&daemon, &other_thread, None);
    for frames in [&mut coord, &mut other] {
        assert!(matches!(next_local(frames).await, In::Ready(_)));
        assert!(matches!(next_local(frames).await, In::CaughtUp(_)));
    }

    let queued = daemon
        .submit(&owner(), queue("scoped-delete"))
        .await
        .expect("queue");
    assert_accepted(&queued);
    let item_id = queued.result.expect("queue ref").id;
    let removed = daemon
        .submit(
            &owner(),
            v1::EditQueueRequest {
                meta: meta(entity(&item_id), 1),
                item_id: item_id.clone(),
                edit: Some(v1::edit_queue_request::Edit::Remove(v1::QueueRemove {})),
                before_id: None,
            },
        )
        .await
        .expect("remove queue item");
    assert_accepted(&removed);
    let doomed = transcript_id.clone();
    daemon
        .host(move |tx| {
            tx.remove::<v1::TranscriptItem>(&doomed);
            Ok(())
        })
        .await
        .expect("host")
        .expect("delete transcript item");
    let head = daemon.head();

    let deleted = |seen: &[(String, String, bool)], kind: &str, id: &str| {
        seen.iter()
            .any(|(k, i, removed)| k == kind && i == id && *removed)
    };
    let live_coord = deltas_until(&mut coord, head).await;
    assert!(deleted(&live_coord, "queue", &item_id));
    assert!(deleted(&live_coord, "transcript", &transcript_id));
    let live_other = deltas_until(&mut other, head).await;
    assert!(
        live_other
            .iter()
            .all(|(kind, _, _)| kind != "queue" && kind != "transcript"),
        "unrelated thread saw {live_other:?}"
    );

    let (_replay_coord_tx, mut replay_coord) =
        open_interest(&daemon, ids::THREAD_COORDINATOR, Some(start));
    let (_replay_other_tx, mut replay_other) = open_interest(&daemon, &other_thread, Some(start));
    for frames in [&mut replay_coord, &mut replay_other] {
        assert!(matches!(next_local(frames).await, In::Ready(_)));
    }
    let replay_coord_seen = deltas_until(&mut replay_coord, head).await;
    let replay_other_seen = deltas_until(&mut replay_other, head).await;
    assert_eq!(
        replay_coord_seen, live_coord,
        "replay filters by the same stored scope"
    );
    assert_eq!(replay_other_seen, live_other);
    shutdown(daemon);
}

#[tokio::test]
async fn plaintext_listener_refuses_non_loopback_without_explicit_opt_in() {
    let dir = TestDir::new("plaintext-remote");
    let daemon = open_seeded(&dir, clock());
    let exposed = tokio::net::TcpListener::bind("0.0.0.0:0")
        .await
        .expect("bind all interfaces");
    let refused = akort_daemon::serve_with_shutdown(exposed, daemon.clone(), async {}).await;
    assert!(
        matches!(
            refused,
            Err(akort_daemon::DaemonError::InsecureListener(addr)) if !addr.ip().is_loopback()
        ),
        "non-loopback plaintext must be refused by default: {refused:?}"
    );
    shutdown(daemon);

    let opted_dir = TestDir::new("plaintext-remote-opt-in");
    let opted = akort_daemon::AkortDaemon::open(
        akort_daemon::DaemonConfig::new(opted_dir.path())
            .with_clock(clock())
            .with_atlas_seed()
            .with_insecure_plaintext_remote(true),
    )
    .expect("open opted-in daemon");
    let exposed = tokio::net::TcpListener::bind("0.0.0.0:0")
        .await
        .expect("bind all interfaces");
    akort_daemon::serve_with_shutdown(exposed, opted.clone(), async {})
        .await
        .expect("explicit opt-in serves");
    shutdown(opted);
}

#[tokio::test]
async fn pairing_persists_only_the_credential_verifier() {
    const DEVICE: &str = "device-tablet";
    const SECRET: &str = "tablet-secret-key-7f3a9c";
    let dir = TestDir::new("pair-redact");
    let daemon = open_seeded(&dir, clock());
    let identity = |key: &str| v1::DeviceIdentity {
        device_id: DEVICE.into(),
        label: "Tablet".into(),
        public_key: key.into(),
        platform_key: "ipados".into(),
    };
    let begun = daemon
        .submit(
            &owner(),
            v1::BeginPairingRequest {
                meta: meta(local(), 0),
                identity: Some(identity(SECRET)),
            },
        )
        .await
        .expect("begin pairing");
    assert_accepted(&begun);
    let pair = v1::PairDeviceRequest {
        meta: meta(local(), 0),
        code_ref: begun.result,
        identity: Some(identity(SECRET)),
    };
    let paired = daemon
        .submit(&owner(), pair.clone())
        .await
        .expect("pair device");
    assert_accepted(&paired);
    assert_eq!(
        daemon.submit(&owner(), pair.clone()).await.expect("replay"),
        paired,
        "replay matches on the redacted ledger bytes"
    );
    let mut other_key = pair;
    other_key.identity = Some(identity("another-secret"));
    assert_rejected(
        &daemon.submit(&owner(), other_key).await.expect("conflict"),
        v1::IssueCode::IdempotencyConflict,
    );

    let holding = |needle: &str| {
        let blob = format!("CAST('{needle}' AS BLOB)");
        count(
            &daemon,
            &format!(
                "SELECT (SELECT COUNT(*) FROM receipts WHERE instr(request, {blob}) > 0 OR instr(receipt, {blob}) > 0)
                      + (SELECT COUNT(*) FROM event_log WHERE instr(body, {blob}) > 0)
                      + (SELECT COUNT(*) FROM entities WHERE instr(body, {blob}) > 0)
                      + (SELECT COUNT(*) FROM state_snapshots WHERE instr(CAST(body AS BLOB), {blob}) > 0)"
            ),
        )
    };
    assert!(holding(DEVICE) >= 2, "the scan can see pairing rows");
    assert_eq!(holding(SECRET), 0, "no raw credential bytes persist");
    assert_eq!(
        count(
            &daemon,
            &format!(
                "SELECT COUNT(*) FROM receipts WHERE method = 'PairDeviceRequest' AND format_version = 1 AND instr(request, CAST('{DEVICE}' AS BLOB)) > 0"
            )
        ),
        1
    );

    let actor = daemon
        .authenticate(None, Some(DEVICE), Some(SECRET), false)
        .expect("paired credential authenticates");
    assert_eq!(actor.device, DEVICE);
    let stored = daemon
        .read(|s| s.internal.device_credentials.get(DEVICE).cloned())
        .expect("verifier");
    assert_eq!(
        stored,
        akort_daemon::daemon::credential_digest(DEVICE, SECRET)
    );
    assert_eq!(
        daemon
            .authenticate(None, Some(DEVICE), Some(&stored), false)
            .expect_err("the stored verifier is not itself a credential")
            .code(),
        tonic::Code::Unauthenticated
    );
    shutdown(daemon);
}

#[tokio::test]
async fn legacy_pairing_credentials_are_upgraded_and_scrubbed_on_open() {
    use prost::Message;
    use sha2::Digest;

    const DEVICE: &str = "device-legacy-tablet";
    const SECRET: &str = "legacy-tablet-secret-9e41b2";
    const ORPHAN: &str = "device-legacy-orphan";
    const ORPHAN_SECRET: &str = "legacy-orphan-secret-4c88d1";

    let legacy_sha256 = |raw: &str| -> String {
        sha2::Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };

    let dir = TestDir::new("legacy-pair-scrub");
    let daemon = open_seeded(&dir, clock());
    let db_path = daemon.database_path().to_path_buf();
    let head = daemon.head();
    let identity = |dev: &str, key: &str| v1::DeviceIdentity {
        device_id: dev.into(),
        label: "Legacy Tablet".into(),
        public_key: key.into(),
        platform_key: "ipados".into(),
    };
    let begin_req = v1::BeginPairingRequest {
        meta: meta(local(), 0),
        identity: Some(identity(DEVICE, SECRET)),
    };
    let begin_rid = begin_req
        .meta
        .as_ref()
        .expect("meta")
        .client_request_id
        .clone();
    let begin_receipt = v1::Receipt {
        client_request_id: begin_rid.clone(),
        target: Some(local()),
        phase: Some(v1::ReceiptPhase::Completed as i32),
        revision: 1,
        result: Some(v1::Ref {
            kind: "pairing_codes".into(),
            id: "pair-legacy-01".into(),
            revision: 1,
            environment_id: ids::ENV_LOCAL.into(),
        }),
        ..Default::default()
    };
    let pair_req = v1::PairDeviceRequest {
        meta: meta(local(), 0),
        code_ref: begin_receipt.result.clone(),
        identity: Some(identity(DEVICE, SECRET)),
    };
    let pair_rid = pair_req
        .meta
        .as_ref()
        .expect("meta")
        .client_request_id
        .clone();
    let pair_receipt = v1::Receipt {
        client_request_id: pair_rid.clone(),
        target: Some(local()),
        phase: Some(v1::ReceiptPhase::Completed as i32),
        revision: 1,
        result: Some(v1::Ref {
            kind: "devices".into(),
            id: DEVICE.into(),
            revision: 1,
            environment_id: ids::ENV_LOCAL.into(),
        }),
        ..Default::default()
    };
    shutdown(daemon);

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open sqlite for legacy seed");
        let begin_raw = begin_req.encode_to_vec();
        let pair_raw = pair_req.encode_to_vec();
        conn.execute(
            "INSERT INTO receipts (actor, environment_id, client_request_id, device_id, method, digest, request, receipt, committed_cursor)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                owner().principal,
                ids::ENV_LOCAL,
                begin_rid,
                owner().device,
                "BeginPairingRequest",
                akort_daemon::clock::digest_hex(&[b"BeginPairingRequest", &begin_raw]),
                begin_raw,
                begin_receipt.encode_to_vec(),
                (head + 1) as i64,
            ],
        )
        .expect("seed legacy begin receipt");
        conn.execute(
            "INSERT INTO receipts (actor, environment_id, client_request_id, device_id, method, digest, request, receipt, committed_cursor)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                owner().principal,
                ids::ENV_LOCAL,
                pair_rid,
                owner().device,
                "PairDeviceRequest",
                akort_daemon::clock::digest_hex(&[b"PairDeviceRequest", &pair_raw]),
                pair_raw,
                pair_receipt.encode_to_vec(),
                (head + 2) as i64,
            ],
        )
        .expect("seed legacy pair receipt");
        for dev_id in [DEVICE, ORPHAN] {
            let device = v1::Device {
                r#ref: Some(v1::Ref {
                    kind: "devices".into(),
                    id: dev_id.into(),
                    revision: 1,
                    environment_id: ids::ENV_LOCAL.into(),
                }),
                label: dev_id.into(),
                principal_id: owner().principal,
                platform_key: "ipados".into(),
                revoked: false,
                ..Default::default()
            };
            conn.execute(
                "INSERT INTO entities (kind, id, body, updated_cursor) VALUES ('devices', ?1, ?2, ?3)",
                rusqlite::params![dev_id, device.encode_to_vec(), (head + 2) as i64],
            )
            .expect("seed legacy device entity");
        }
        let raw_snapshot: String = conn
            .query_row(
                "SELECT body FROM state_snapshots WHERE key = 'internal'",
                [],
                |row| row.get(0),
            )
            .expect("read internal snapshot");
        let mut snapshot: serde_json::Value =
            serde_json::from_str(&raw_snapshot).expect("parse snapshot");
        let obj = snapshot.as_object_mut().expect("snapshot object");
        obj.remove("credential_verifier_version");
        obj.remove("devices_requiring_repair");
        let creds = obj
            .get_mut("device_credentials")
            .and_then(|v| v.as_object_mut())
            .expect("device_credentials map");
        creds.insert(
            DEVICE.into(),
            serde_json::Value::String(legacy_sha256(SECRET)),
        );
        creds.insert(
            ORPHAN.into(),
            serde_json::Value::String(legacy_sha256(ORPHAN_SECRET)),
        );
        conn.execute(
            "UPDATE state_snapshots SET body = ?1 WHERE key = 'internal'",
            rusqlite::params![serde_json::to_string(&snapshot).expect("serialize snapshot")],
        )
        .expect("write legacy snapshot");
        let seeded_raw: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM receipts WHERE instr(request, CAST(?1 AS BLOB)) > 0",
                rusqlite::params![SECRET],
                |row| row.get(0),
            )
            .expect("confirm raw secret present before open");
        assert_eq!(
            seeded_raw, 2,
            "both legacy receipts hold raw secret before upgrade"
        );
    }

    let daemon = open_seeded(&dir, clock());
    let holding = |daemon: &akort_daemon::AkortDaemon, needle: &str| {
        let blob = format!("CAST('{needle}' AS BLOB)");
        count(
            daemon,
            &format!(
                "SELECT (SELECT COUNT(*) FROM receipts WHERE instr(request, {blob}) > 0 OR instr(receipt, {blob}) > 0)
                      + (SELECT COUNT(*) FROM event_log WHERE instr(body, {blob}) > 0)
                      + (SELECT COUNT(*) FROM entities WHERE instr(body, {blob}) > 0)
                      + (SELECT COUNT(*) FROM state_snapshots WHERE instr(CAST(body AS BLOB), {blob}) > 0)"
            ),
        )
    };
    assert!(holding(&daemon, DEVICE) >= 2, "scan can see device rows");
    assert_eq!(
        holding(&daemon, SECRET),
        0,
        "zero raw secret bytes in SQL tables"
    );
    assert_eq!(
        holding(&daemon, ORPHAN_SECRET),
        0,
        "zero orphan secret bytes in SQL tables"
    );
    let raw_file = std::fs::read(daemon.database_path()).expect("read sqlite file");
    assert!(
        !raw_file
            .windows(SECRET.len())
            .any(|window| window == SECRET.as_bytes()),
        "zero raw secret bytes in SQLite file after vacuum"
    );

    assert_eq!(
        daemon
            .submit(&owner(), pair_req.clone())
            .await
            .expect("replay legacy pair"),
        pair_receipt,
        "replaying original PairDeviceRequest matches scrubbed ledger bytes"
    );
    assert_eq!(
        daemon
            .submit(&owner(), begin_req.clone())
            .await
            .expect("replay legacy begin"),
        begin_receipt,
        "replaying original BeginPairingRequest matches scrubbed ledger bytes"
    );
    let mut wrong_replay = pair_req.clone();
    wrong_replay.identity = Some(identity(DEVICE, "different-secret"));
    assert_rejected(
        &daemon
            .submit(&owner(), wrong_replay)
            .await
            .expect("conflict replay"),
        v1::IssueCode::IdempotencyConflict,
    );

    let actor = daemon
        .authenticate(None, Some(DEVICE), Some(SECRET), false)
        .expect("upgraded device authenticates seamlessly");
    assert_eq!(actor.device, DEVICE);
    assert_eq!(
        daemon.read(|s| s.internal.device_credentials.get(DEVICE).cloned()),
        Some(akort_daemon::daemon::credential_digest(DEVICE, SECRET))
    );

    let orphan_err = daemon
        .authenticate(None, Some(ORPHAN), Some(ORPHAN_SECRET), false)
        .expect_err("unrecoverable legacy verifier requires re-pairing");
    assert_eq!(orphan_err.code(), tonic::Code::Unauthenticated);
    assert!(
        orphan_err.message().contains("re-pairing"),
        "expected re-pairing error, got {orphan_err:?}"
    );
    assert!(daemon.read(|s| s.internal.devices_requiring_repair.contains(ORPHAN)));
    assert!(daemon.read(|s| !s.internal.device_credentials.contains_key(ORPHAN)));

    let repair_begin = daemon
        .submit(
            &owner(),
            v1::BeginPairingRequest {
                meta: meta(local(), 0),
                identity: Some(identity(ORPHAN, "new-orphan-secret")),
            },
        )
        .await
        .expect("re-pair begin");
    assert_accepted(&repair_begin);
    let repair_done = daemon
        .submit(
            &owner(),
            v1::PairDeviceRequest {
                meta: meta(local(), 0),
                code_ref: repair_begin.result,
                identity: Some(identity(ORPHAN, "new-orphan-secret")),
            },
        )
        .await
        .expect("re-pair finish");
    assert_accepted(&repair_done);
    assert!(daemon.read(|s| !s.internal.devices_requiring_repair.contains(ORPHAN)));
    assert_eq!(
        daemon
            .authenticate(None, Some(ORPHAN), Some("new-orphan-secret"), false)
            .expect("re-paired device authenticates")
            .device,
        ORPHAN
    );
    shutdown(daemon);

    let reopened = open_seeded(&dir, clock());
    assert_eq!(
        reopened
            .authenticate(None, Some(DEVICE), Some(SECRET), false)
            .expect("idempotent reopen preserves upgraded credential")
            .device,
        DEVICE
    );
    assert_eq!(
        reopened
            .submit(&owner(), pair_req)
            .await
            .expect("replay after second reopen"),
        pair_receipt
    );
    shutdown(reopened);
}

fn stage_message(target: v1::Target, text: &str) -> v1::StageBatchRequest {
    v1::StageBatchRequest {
        meta: meta(target, 0),
        batch_id: rid(),
        purpose: Some(v1::StagePurpose::MessageBody as i32),
        ordinal: 0,
        digest: akort_daemon::staging::digest(text.as_bytes()),
        chunk: text.as_bytes().to_vec(),
        final_chunk: true,
    }
}

#[tokio::test]
async fn queue_and_edit_queue_enforce_staged_targets_and_one_canonical_thread() {
    let dir = TestDir::new("queue-staged-target");
    let daemon = open_seeded(&dir, clock());
    let client_thread = daemon
        .read(|s| {
            s.get::<v1::Agent>(ids::AGENT_CLIENT)
                .map(|a| a.thread_id.clone())
        })
        .expect("client thread");
    let thread_target = |agent: &str, thread: &str| v1::Target {
        entity_id: Some(agent.into()),
        thread_id: Some(thread.into()),
        ..local()
    };
    let canonical_thread_target = |mission_id: &str, agent: &str, thread: &str| v1::Target {
        mission_id: Some(mission_id.into()),
        ..thread_target(agent, thread)
    };
    let coordinator = thread_target(ids::AGENT_COORDINATOR, ids::THREAD_COORDINATOR);
    let canonical_coordinator = canonical_thread_target(
        ids::MISSION_LIVE,
        ids::AGENT_COORDINATOR,
        ids::THREAD_COORDINATOR,
    );
    let client = thread_target(ids::AGENT_CLIENT, &client_thread);
    let canonical_client =
        canonical_thread_target(ids::MISSION_LIVE, ids::AGENT_CLIENT, &client_thread);
    let wrong_mission_coord = canonical_thread_target(
        ids::MISSION_SEARCH,
        ids::AGENT_COORDINATOR,
        ids::THREAD_COORDINATOR,
    );
    let stage = |target: v1::Target, text: &str| {
        let daemon = daemon.clone();
        let request = stage_message(target, text);
        async move {
            let sealed = daemon.submit(&owner(), request).await.expect("stage");
            assert_accepted(&sealed);
            sealed.result.expect("sealed ref")
        }
    };
    let queue_to = |target: v1::Target, message: v1::Ref| v1::QueueRequest {
        meta: meta(target, 0),
        message_ref: Some(message),
    };
    let for_coordinator = stage(canonical_coordinator, "for the coordinator").await;
    let for_client = stage(canonical_client, "for the client").await;
    let for_wrong_mission = stage(wrong_mission_coord.clone(), "for search mission").await;

    let cross_target = daemon
        .submit(&owner(), queue_to(client.clone(), for_coordinator.clone()))
        .await
        .expect("cross-target queue");
    assert_rejected(&cross_target, v1::IssueCode::PermissionDenied);
    let cross_mission = daemon
        .submit(
            &owner(),
            queue_to(coordinator.clone(), for_wrong_mission.clone()),
        )
        .await
        .expect("cross-mission queue batch");
    assert_rejected(&cross_mission, v1::IssueCode::PermissionDenied);
    let contradictory_mission = daemon
        .submit(&owner(), queue_to(wrong_mission_coord, for_wrong_mission))
        .await
        .expect("contradictory mission queue");
    assert_rejected(&contradictory_mission, v1::IssueCode::InvalidArgument);
    let inconsistent = daemon
        .submit(
            &owner(),
            queue_to(
                thread_target(ids::AGENT_COORDINATOR, &client_thread),
                for_coordinator.clone(),
            ),
        )
        .await
        .expect("inconsistent queue target");
    assert_rejected(&inconsistent, v1::IssueCode::InvalidArgument);
    let queued = daemon
        .submit(&owner(), queue_to(coordinator, for_coordinator))
        .await
        .expect("queue");
    assert_accepted(&queued);
    let item_id = queued.result.expect("queue ref").id;

    let edit = |target: v1::Target, message: v1::Ref| {
        let revision = daemon
            .read(|s| {
                s.get::<v1::QueueItem>(&item_id)
                    .and_then(|i| i.r#ref.clone())
            })
            .expect("item")
            .revision;
        v1::EditQueueRequest {
            meta: meta(target, revision),
            item_id: item_id.clone(),
            edit: Some(v1::edit_queue_request::Edit::ReplaceMessageRef(message)),
            before_id: None,
        }
    };
    let item_target = |thread: &str| v1::Target {
        entity_id: Some(item_id.clone()),
        thread_id: Some(thread.into()),
        ..local()
    };
    let cross_edit = daemon
        .submit(
            &owner(),
            edit(item_target(ids::THREAD_COORDINATOR), for_client),
        )
        .await
        .expect("cross-target edit");
    assert_rejected(&cross_edit, v1::IssueCode::PermissionDenied);

    let spoofed_scope = v1::Target {
        node_id: Some("node-other".into()),
        ..local()
    };
    let for_spoofed_scope = stage(spoofed_scope.clone(), "smuggled body").await;
    let smuggled_edit = daemon
        .submit(&owner(), edit(spoofed_scope, for_spoofed_scope))
        .await
        .expect("spoofed request target must not bypass stored queue item scope");
    assert_rejected(&smuggled_edit, v1::IssueCode::PermissionDenied);

    let environment_wide = stage(local(), "replacement").await;
    let wrong_thread = daemon
        .submit(
            &owner(),
            edit(item_target(&client_thread), environment_wide.clone()),
        )
        .await
        .expect("edit naming another thread");
    assert_rejected(&wrong_thread, v1::IssueCode::InvalidArgument);
    let replaced = daemon
        .submit(
            &owner(),
            edit(
                item_target(ids::THREAD_COORDINATOR),
                environment_wide.clone(),
            ),
        )
        .await
        .expect("edit");
    assert_accepted(&replaced);
    assert_eq!(
        daemon.read(|s| s
            .get::<v1::QueueItem>(&item_id)
            .and_then(|i| i.message_ref.clone())),
        Some(environment_wide)
    );

    let canonical_item_target = v1::Target {
        mission_id: Some(ids::MISSION_LIVE.into()),
        thread_id: Some(ids::THREAD_COORDINATOR.into()),
        entity_id: Some(item_id.clone()),
        ..local()
    };
    let for_item = stage(canonical_item_target, "item-scoped replacement").await;
    let scoped_replaced = daemon
        .submit(
            &owner(),
            edit(item_target(ids::THREAD_COORDINATOR), for_item.clone()),
        )
        .await
        .expect("canonical item-scoped edit");
    assert_accepted(&scoped_replaced);
    assert_eq!(
        daemon.read(|s| s
            .get::<v1::QueueItem>(&item_id)
            .and_then(|i| i.message_ref.clone())),
        Some(for_item)
    );
    shutdown(daemon);
}

fn open_mission_interest(
    daemon: &std::sync::Arc<akort_daemon::AkortDaemon>,
    after_cursor: Option<u64>,
) -> (
    tokio::sync::mpsc::Sender<Result<v1::ClientFrame, tonic::Status>>,
    Frames,
) {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<v1::ClientFrame, tonic::Status>>(4);
    let frames = akort_daemon::stream::sync_events(
        daemon.clone(),
        owner(),
        tokio_stream::wrappers::ReceiverStream::new(rx),
    );
    tx.try_send(Ok(v1::ClientFrame {
        frame: Some(Out::Subscribe(v1::SubscribeRequest {
            interest_id: "mission-agents".into(),
            generation: 1,
            target: Some(mission(ids::MISSION_LIVE)),
            collection: "agents".into(),
            filter: String::new(),
            after_cursor,
            stream_epoch: Some(daemon.stream_epoch().into()),
        })),
    }))
    .expect("subscribe");
    (tx, frames)
}

#[tokio::test]
async fn spawned_queued_child_reaches_mission_interest_live_and_on_replay() {
    let dir = TestDir::new("spawn-scope");
    let daemon = open_seeded(&dir, clock());
    daemon
        .host(|tx| {
            let pool = v1::Pool {
                r#ref: Some(tx.make_ref("pools", "empty-pool", 1)),
                pool_key: "empty-pool".into(),
                harness_key: ids::HARNESS_CODEX.into(),
                label: "Empty".into(),
                account_count: 0,
            };
            tx.put(pool);
            Ok(())
        })
        .await
        .expect("host")
        .expect("seed an account-less pool");
    let start = daemon.head();
    let (_live_tx, mut live) = open_mission_interest(&daemon, None);
    assert!(matches!(next_local(&mut live).await, In::Ready(_)));
    assert!(matches!(next_local(&mut live).await, In::CaughtUp(_)));

    let spawned = daemon
        .submit(
            &owner(),
            v1::SpawnRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                parent_id: ids::AGENT_COORDINATOR.into(),
                role_key: "researcher".into(),
                stages_ref: Some(v1::Ref {
                    kind: "stages".into(),
                    id: "guided".into(),
                    ..Default::default()
                }),
                route_ref: Some(v1::Ref {
                    kind: "pools".into(),
                    id: "empty-pool".into(),
                    ..Default::default()
                }),
                wave_id: None,
            },
        )
        .await
        .expect("spawn");
    assert_accepted(&spawned);
    let child = spawned.result.expect("agent ref").id;
    assert_eq!(
        daemon.read(|s| s.get::<v1::Agent>(&child).and_then(|a| a.state)),
        Some(v1::AgentState::Queued as i32)
    );
    let head = daemon.head();

    let reached = |seen: &[(String, String, bool)]| {
        seen.iter()
            .any(|(kind, id, _)| kind == "agents" && id == &child)
    };
    let live_seen = deltas_until(&mut live, head).await;
    assert!(
        reached(&live_seen),
        "live interest missed {child}: {live_seen:?}"
    );
    let (_replay_tx, mut replay) = open_mission_interest(&daemon, Some(start));
    assert!(matches!(next_local(&mut replay).await, In::Ready(_)));
    let replay_seen = deltas_until(&mut replay, head).await;
    assert!(
        reached(&replay_seen),
        "replay missed {child}: {replay_seen:?}"
    );
    assert_eq!(replay_seen, live_seen, "replay filters by the stored scope");
    shutdown(daemon);
}

#[tokio::test]
async fn legacy_sha256_shaped_secret_is_unconditionally_scrubbed_by_format_version() {
    use prost::Message;
    use sha2::Digest;

    const DEVICE: &str = "device-sha256-secret";
    const SECRET: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let legacy_sha256 = |raw: &str| -> String {
        sha2::Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };

    let dir = TestDir::new("legacy-sha256-shaped-scrub");
    let daemon = open_seeded(&dir, clock());
    let db_path = daemon.database_path().to_path_buf();
    let head = daemon.head();
    let identity = |key: &str| v1::DeviceIdentity {
        device_id: DEVICE.into(),
        label: "Sha256 Shaped".into(),
        public_key: key.into(),
        platform_key: "ipados".into(),
    };
    let begin_req = v1::BeginPairingRequest {
        meta: meta(local(), 0),
        identity: Some(identity(SECRET)),
    };
    let begin_rid = begin_req
        .meta
        .as_ref()
        .expect("meta")
        .client_request_id
        .clone();
    let begin_receipt = v1::Receipt {
        client_request_id: begin_rid.clone(),
        target: Some(local()),
        phase: Some(v1::ReceiptPhase::Completed as i32),
        revision: 1,
        result: Some(v1::Ref {
            kind: "pairing_codes".into(),
            id: "pair-sha256-01".into(),
            revision: 1,
            environment_id: ids::ENV_LOCAL.into(),
        }),
        ..Default::default()
    };
    let pair_req = v1::PairDeviceRequest {
        meta: meta(local(), 0),
        code_ref: begin_receipt.result.clone(),
        identity: Some(identity(SECRET)),
    };
    let pair_rid = pair_req
        .meta
        .as_ref()
        .expect("meta")
        .client_request_id
        .clone();
    let pair_receipt = v1::Receipt {
        client_request_id: pair_rid.clone(),
        target: Some(local()),
        phase: Some(v1::ReceiptPhase::Completed as i32),
        revision: 1,
        result: Some(v1::Ref {
            kind: "devices".into(),
            id: DEVICE.into(),
            revision: 1,
            environment_id: ids::ENV_LOCAL.into(),
        }),
        ..Default::default()
    };
    shutdown(daemon);

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open sqlite");
        let begin_raw = begin_req.encode_to_vec();
        let pair_raw = pair_req.encode_to_vec();
        conn.execute(
            "INSERT INTO receipts (actor, environment_id, client_request_id, device_id, method, digest, request, receipt, committed_cursor, format_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)",
            rusqlite::params![
                owner().principal,
                ids::ENV_LOCAL,
                begin_rid,
                owner().device,
                "BeginPairingRequest",
                akort_daemon::clock::digest_hex(&[b"BeginPairingRequest", &begin_raw]),
                begin_raw,
                begin_receipt.encode_to_vec(),
                (head + 1) as i64,
            ],
        )
        .expect("seed format_version=0 begin");
        conn.execute(
            "INSERT INTO receipts (actor, environment_id, client_request_id, device_id, method, digest, request, receipt, committed_cursor, format_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)",
            rusqlite::params![
                owner().principal,
                ids::ENV_LOCAL,
                pair_rid,
                owner().device,
                "PairDeviceRequest",
                akort_daemon::clock::digest_hex(&[b"PairDeviceRequest", &pair_raw]),
                pair_raw,
                pair_receipt.encode_to_vec(),
                (head + 2) as i64,
            ],
        )
        .expect("seed format_version=0 pair");
        let device = v1::Device {
            r#ref: Some(v1::Ref {
                kind: "devices".into(),
                id: DEVICE.into(),
                revision: 1,
                environment_id: ids::ENV_LOCAL.into(),
            }),
            label: DEVICE.into(),
            principal_id: owner().principal,
            platform_key: "ipados".into(),
            revoked: false,
            ..Default::default()
        };
        conn.execute(
            "INSERT INTO entities (kind, id, body, updated_cursor) VALUES ('devices', ?1, ?2, ?3)",
            rusqlite::params![DEVICE, device.encode_to_vec(), (head + 2) as i64],
        )
        .expect("seed device entity");
        let raw_snapshot: String = conn
            .query_row(
                "SELECT body FROM state_snapshots WHERE key = 'internal'",
                [],
                |row| row.get(0),
            )
            .expect("read snapshot");
        let mut snapshot: serde_json::Value =
            serde_json::from_str(&raw_snapshot).expect("parse snapshot");
        let obj = snapshot.as_object_mut().expect("snapshot object");
        obj.remove("credential_verifier_version");
        obj.get_mut("device_credentials")
            .and_then(|v| v.as_object_mut())
            .expect("device_credentials")
            .insert(
                DEVICE.into(),
                serde_json::Value::String(legacy_sha256(SECRET)),
            );
        conn.execute(
            "UPDATE state_snapshots SET body = ?1 WHERE key = 'internal'",
            rusqlite::params![serde_json::to_string(&snapshot).expect("serialize")],
        )
        .expect("write snapshot");
    }

    let daemon = open_seeded(&dir, clock());
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM receipts WHERE method IN ('BeginPairingRequest', 'PairDeviceRequest') AND format_version = 0"
        ),
        0,
        "all legacy pairing receipts upgraded to format_version = 1"
    );
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM receipts WHERE method IN ('BeginPairingRequest', 'PairDeviceRequest') AND format_version = 1"
        ),
        2
    );
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM meta WHERE key = 'credential_scrub_pending' AND value = '0'"
        ),
        1
    );
    let blob = format!("CAST('{SECRET}' AS BLOB)");
    assert_eq!(
        count(
            &daemon,
            &format!(
                "SELECT (SELECT COUNT(*) FROM receipts WHERE instr(request, {blob}) > 0 OR instr(receipt, {blob}) > 0)
                      + (SELECT COUNT(*) FROM event_log WHERE instr(body, {blob}) > 0)
                      + (SELECT COUNT(*) FROM entities WHERE instr(body, {blob}) > 0)
                      + (SELECT COUNT(*) FROM state_snapshots WHERE instr(CAST(body AS BLOB), {blob}) > 0)"
            )
        ),
        0,
        "zero raw sha256-shaped secret bytes in SQL"
    );
    let contains_secret = |path: &std::path::Path| -> bool {
        std::fs::read(path)
            .map(|bytes| bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()))
            .unwrap_or(false)
    };
    let wal_path = std::path::PathBuf::from(format!("{}-wal", daemon.database_path().display()));
    assert!(
        !contains_secret(daemon.database_path()),
        "zero raw secret bytes in SQLite file"
    );
    assert!(
        !contains_secret(&wal_path),
        "zero raw secret bytes in WAL file"
    );

    assert_eq!(
        daemon
            .submit(&owner(), pair_req.clone())
            .await
            .expect("replay pair"),
        pair_receipt
    );
    assert_eq!(
        daemon
            .submit(&owner(), begin_req)
            .await
            .expect("replay begin"),
        begin_receipt
    );
    assert_eq!(
        daemon
            .authenticate(None, Some(DEVICE), Some(SECRET), false)
            .expect("sha256-shaped secret authenticates")
            .device,
        DEVICE
    );
    let stored = daemon
        .read(|s| s.internal.device_credentials.get(DEVICE).cloned())
        .expect("canonical verifier");
    assert_eq!(
        stored,
        akort_daemon::daemon::credential_digest(DEVICE, SECRET)
    );
    shutdown(daemon);

    let reopened = open_seeded(&dir, clock());
    assert_eq!(
        reopened
            .authenticate(None, Some(DEVICE), Some(SECRET), false)
            .expect("second reopen does not double-hash format_version=1 receipt")
            .device,
        DEVICE
    );
    assert_eq!(
        reopened
            .submit(&owner(), pair_req)
            .await
            .expect("replay after second reopen"),
        pair_receipt
    );
    shutdown(reopened);
}

#[tokio::test]
async fn pending_credential_scrub_flag_retries_compaction_when_receipts_are_already_v1() {
    const SENTINEL: &str = "uncompacted-scrub-sentinel-8a4f2c91d0e7";

    let dir = TestDir::new("pending-scrub-retry");
    let daemon = open_seeded(&dir, clock());
    let db_path = daemon.database_path().to_path_buf();
    let begun = daemon
        .submit(
            &owner(),
            v1::BeginPairingRequest {
                meta: meta(local(), 0),
                identity: Some(v1::DeviceIdentity {
                    device_id: "device-v1".into(),
                    label: "V1".into(),
                    public_key: "v1-secret".into(),
                    platform_key: "ipados".into(),
                }),
            },
        )
        .await
        .expect("begin");
    assert_accepted(&begun);
    assert_eq!(
        count(
            &daemon,
            "SELECT COUNT(*) FROM receipts WHERE format_version < 1"
        ),
        0
    );
    shutdown(daemon);

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open sqlite");
        conn.pragma_update(None, "secure_delete", "OFF")
            .expect("disable secure_delete to leave deleted sentinel bytes in freelist");
        let payload = format!("{SENTINEL}{}", "x".repeat(4096));
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('stale_sentinel', ?1)",
            rusqlite::params![payload],
        )
        .expect("insert sentinel");
        conn.execute("DELETE FROM meta WHERE key = 'stale_sentinel'", [])
            .expect("delete sentinel");
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('credential_scrub_pending', '1')
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [],
        )
        .expect("mark credential_scrub_pending=1");
    }

    let raw_before = std::fs::read(&db_path).expect("read sqlite before reopen");
    assert!(
        raw_before
            .windows(SENTINEL.len())
            .any(|w| w == SENTINEL.as_bytes()),
        "deleted sentinel bytes must be present on disk before compaction"
    );

    let reopened = open_seeded(&dir, clock());
    assert_eq!(
        count(
            &reopened,
            "SELECT COUNT(*) FROM receipts WHERE format_version < 1"
        ),
        0
    );
    assert_eq!(
        count(
            &reopened,
            "SELECT COUNT(*) FROM meta WHERE key = 'credential_scrub_pending' AND value = '0'"
        ),
        1,
        "pending flag must be cleared to '0' after verified compaction"
    );
    let raw_after = std::fs::read(reopened.database_path()).expect("read sqlite after reopen");
    assert!(
        !raw_after
            .windows(SENTINEL.len())
            .any(|w| w == SENTINEL.as_bytes()),
        "VACUUM must remove stale bytes even when all receipts were already format_version=1"
    );
    let wal_path = std::path::PathBuf::from(format!("{}-wal", reopened.database_path().display()));
    if let Ok(wal_bytes) = std::fs::read(&wal_path) {
        assert!(
            !wal_bytes
                .windows(SENTINEL.len())
                .any(|w| w == SENTINEL.as_bytes()),
            "verified wal_checkpoint(TRUNCATE) must leave zero sentinel bytes in WAL"
        );
    }
    shutdown(reopened);
}
