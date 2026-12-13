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
    assert_eq!(subtree.rows.len(), 12, "Coordinator plus eleven leads");
    assert_eq!(
        subtree.page.as_ref().and_then(|p| p.total_count_hint),
        Some(12)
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

fn with_device<T>(value: T, device: &str) -> tonic::Request<T> {
    let mut request = tonic::Request::new(value);
    request.metadata_mut().insert(
        akort_daemon::server::DEVICE_HEADER,
        device.parse().expect("header"),
    );
    request
}

#[tokio::test]
async fn revoked_and_unknown_devices_rejected_on_unary_and_sync_events() {
    let dir = TestDir::new("auth-revoke");
    let daemon = open_seeded(&dir, clock());
    assert_eq!(
        daemon
            .authenticate(None, None, false)
            .expect_err("non-loopback without credentials")
            .code(),
        tonic::Code::Unauthenticated
    );
    assert_eq!(
        daemon
            .authenticate(None, Some("desktop-local"), false)
            .expect_err("non-loopback claiming trusted local")
            .code(),
        tonic::Code::Unauthenticated
    );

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
            .authenticate(None, None, true)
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
    let unknown_unary = missions
        .list_missions(with_device(
            v1::ListMissionsRequest {
                window: window(10, ""),
            },
            "device-unknown",
        ))
        .await
        .expect_err("unknown device rejected on unary");
    assert_eq!(unknown_unary.code(), tonic::Code::Unauthenticated);

    let (_unknown_tx, unknown_rx) = tokio::sync::mpsc::channel::<v1::ClientFrame>(4);
    let unknown_stream = EventStreamServiceClient::new(channel.clone())
        .sync_events(with_device(
            tokio_stream::wrappers::ReceiverStream::new(unknown_rx),
            "device-unknown",
        ))
        .await
        .expect_err("unknown device rejected on sync_events");
    assert_eq!(unknown_stream.code(), tonic::Code::Unauthenticated);

    missions
        .list_missions(with_device(
            v1::ListMissionsRequest {
                window: window(10, ""),
            },
            "device-phone",
        ))
        .await
        .expect("paired phone allowed before revocation");

    let (phone_tx, phone_rx) = tokio::sync::mpsc::channel::<v1::ClientFrame>(8);
    let mut phone_stream = EventStreamServiceClient::new(channel.clone())
        .sync_events(with_device(
            tokio_stream::wrappers::ReceiverStream::new(phone_rx),
            "device-phone",
        ))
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

    let revoked = EnvironmentServiceClient::new(channel.clone())
        .revoke_device(v1::RevokeDeviceRequest {
            meta: meta(local(), 0),
            device_id: "device-phone".into(),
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
        .list_missions(with_device(
            v1::ListMissionsRequest {
                window: window(10, ""),
            },
            "device-phone",
        ))
        .await
        .expect_err("revoked device rejected on unary list");
    assert_eq!(unary_after.code(), tonic::Code::PermissionDenied);

    let mut bad_cmd = queue("blocked");
    bad_cmd.meta.as_mut().expect("meta").device_id = "device-phone".into();
    let cmd_after = missions
        .queue(with_device(bad_cmd, "device-phone"))
        .await
        .expect_err("revoked device rejected on unary command");
    assert_eq!(cmd_after.code(), tonic::Code::PermissionDenied);

    let (_new_tx, new_rx) = tokio::sync::mpsc::channel::<v1::ClientFrame>(4);
    let stream_after = EventStreamServiceClient::new(channel.clone())
        .sync_events(with_device(
            tokio_stream::wrappers::ReceiverStream::new(new_rx),
            "device-phone",
        ))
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
