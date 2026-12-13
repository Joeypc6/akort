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
    assert_eq!(
        subtree.rows.len(),
        8,
        "Coordinator plus seven visible leads"
    );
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
            account_key: Some("north".into()),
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
        .find(|m| {
            m.r#ref
                .as_ref()
                .is_some_and(|r| r.id == ids::MISSION_LIVE_COURIER)
        })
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
        .get_lane_gate(node(ids::LANE_MAP_VIEW))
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
    assert_eq!(environments.rows.len(), 2);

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
