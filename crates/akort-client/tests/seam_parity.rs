//! Shadow ↔ loopback gRPC seam parity: each scenario runs the same `AkortStore` code on both `BackendMode`s and compares observations.

mod common;

use std::fmt::Debug;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use akort_client::shadow::atlas::*;
use akort_client::{
    AkortClient, AkortStore, BackendMode, ClientError, Collection, Command, ConnectionState,
    InterestPhase, InterestSpec, ScenarioInput, ShadowControls, StoreSnapshot, connect, v1,
};
use akort_daemon::clock::ManualClock;
use akort_daemon::{AkortDaemon, DaemonConfig, DaemonError};
use common::{issue_code, phase, scope, until, within};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Shadow,
    Grpc,
}

/// A live `akortd` on a loopback listener, seeded with the Atlas scene in its own state directory.
struct Live {
    daemon: Arc<AkortDaemon>,
    endpoint: String,
    stop: Option<oneshot::Sender<()>>,
    server: Option<JoinHandle<Result<(), DaemonError>>>,
    dir: PathBuf,
}

impl Live {
    async fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("akort-seam-{}", uuid::Uuid::now_v7()));
        let clock = Arc::new(ManualClock::new(epoch_time()));
        // The loopback client authenticates as the same device its store stamps on every command.
        let daemon = AkortDaemon::open(
            DaemonConfig::new(&dir)
                .with_clock(clock)
                .with_atlas_seed()
                .with_trusted_local_device(Some(common::DEVICE.to_owned())),
        )
        .expect("open seeded daemon");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let endpoint = format!("grpc://{}", listener.local_addr().expect("local addr"));
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(akort_daemon::serve_with_shutdown(
            listener,
            daemon.clone(),
            async {
                let _ = stopped.await;
            },
        ));
        Self {
            daemon,
            endpoint,
            stop: Some(stop),
            server: Some(server),
            dir,
        }
    }

    /// Signals shutdown and awaits the drained server; committed state stays in the writer.
    async fn shutdown(&mut self) -> Result<(), DaemonError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        match self.server.take() {
            Some(server) => within(server).await.expect("server task"),
            None => Ok(()),
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.daemon.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Test-only fault and fixture injection; production code paths stay identical across backends.
enum Driver {
    Shadow(ShadowControls),
    Live(Live),
}

struct Backend {
    kind: Kind,
    client: Arc<dyn AkortClient>,
    store: AkortStore,
    driver: Driver,
}

fn live(snapshot: &StoreSnapshot, interest: &str) -> bool {
    snapshot
        .interest(interest)
        .is_some_and(|i| i.phase == InterestPhase::Live && i.applied_cursor.is_some())
}

fn queue_interest() -> InterestSpec {
    InterestSpec {
        interest_id: "queue-coordinator".into(),
        collection: Collection::Queue,
        target: v1::Target {
            thread_id: Some(THREAD_COORDINATOR.into()),
            ..Default::default()
        },
        filter: String::new(),
        page_size: 0,
    }
}

/// The only difference between the two harnesses is the `BackendMode` handed to `connect`.
async fn backend(kind: Kind) -> Backend {
    let live_daemon = match kind {
        Kind::Shadow => None,
        Kind::Grpc => Some(Live::start().await),
    };
    let mode = match &live_daemon {
        None => BackendMode::Shadow,
        Some(live) => BackendMode::parse(&live.endpoint).expect("grpc flag"),
    };
    let connected = connect(mode).await.expect("connect");
    let driver = match live_daemon {
        None => Driver::Shadow(connected.shadow.clone().expect("shadow controls")),
        Some(live) => {
            assert!(
                connected.shadow.is_none(),
                "gRPC mode never carries Shadow controls"
            );
            Driver::Live(live)
        }
    };
    let store = AkortStore::new(connected.client.clone(), scope());
    store.open_environment_interest();
    store.open_interest(queue_interest());
    store.open_interest(InterestSpec {
        interest_id: "tree-live".into(),
        collection: Collection::Agents,
        target: v1::Target {
            mission_id: Some(MISSION_LIVE.into()),
            entity_id: Some(AGENT_COORDINATOR.into()),
            ..Default::default()
        },
        filter: String::new(),
        page_size: 200,
    });
    store.start();
    until(&store, |s| {
        live(s, "environment") && live(s, "queue-coordinator") && live(s, "tree-live")
    })
    .await;
    Backend {
        kind,
        client: connected.client,
        store,
        driver,
    }
}

impl Backend {
    async fn check_green(&self, pr_id: &str, check: &str) {
        match &self.driver {
            Driver::Shadow(controls) => controls
                .inject(ScenarioInput::CiCheck {
                    pr_id: pr_id.into(),
                    check_name: check.into(),
                    status: v1::CheckStatus::Success,
                })
                .await
                .expect("inject check"),
            Driver::Live(live) => live
                .daemon
                .observe_check(pr_id, check, HEAD_248, v1::CheckStatus::Success)
                .await
                .expect("observe check"),
        }
    }

    async fn recovery_pause(&self, leads: &[&str]) {
        let leads: Vec<String> = leads.iter().map(|l| (*l).to_owned()).collect();
        match &self.driver {
            Driver::Shadow(controls) => controls
                .inject(ScenarioInput::LinkUp {
                    recovery_paused: leads,
                })
                .await
                .expect("inject link-up"),
            Driver::Live(live) => {
                live.daemon
                    .recovery_pause("recovery-seam-parity", leads)
                    .await
                    .expect("recovery pause");
            }
        }
    }

    fn mission_checkpoint(&self, mission_id: &str) -> Option<v1::Ref> {
        match &self.driver {
            Driver::Shadow(controls) => controls.mission_checkpoint(mission_id),
            Driver::Live(live) => live
                .daemon
                .read(|s| akort_daemon::remote::mission_checkpoint(s, mission_id)),
        }
    }

    async fn confirm_transfer_to_studio(&self, handoff_id: &str) {
        match &self.driver {
            Driver::Shadow(controls) => {
                controls
                    .confirm_transfer(handoff_id)
                    .expect("confirm transfer");
            }
            Driver::Live(live) => {
                let studio_dir = live.dir.join("studio");
                let studio = AkortDaemon::open(
                    DaemonConfig::new(&studio_dir)
                        .with_clock(Arc::new(ManualClock::new(epoch_time())))
                        .with_environment(ENV_STUDIO, "Studio"),
                )
                .expect("open studio peer");
                let linked = studio
                    .submit(
                        &akort_daemon::Actor::owner(),
                        v1::LinkEnvironmentRequest {
                            meta: Some(v1::CommandMeta {
                                client_request_id: akort_proto::new_request_id(),
                                target: Some(v1::Target {
                                    environment_id: ENV_STUDIO.into(),
                                    ..Default::default()
                                }),
                                expected_revision: 0,
                                device_id: "desktop-local".into(),
                            }),
                            route_ref: Some(v1::Ref {
                                kind: "tailscale".into(),
                                id: "local.tailnet.ts.net".into(),
                                revision: 0,
                                environment_id: ENV_LOCAL.into(),
                            }),
                        },
                    )
                    .await
                    .expect("link origin on studio");
                assert_ne!(phase(&linked), v1::ReceiptPhase::Rejected);
                let peer = akort_daemon::remote::LoopbackPeer::new(studio.clone());
                live.daemon
                    .confirm_transfer(handoff_id, &peer)
                    .await
                    .expect("confirm transfer");
                studio.shutdown();
            }
        }
    }

    fn close(self) {
        self.store.close();
    }
}

/// Runs `scenario` on both backends and requires identical observations.
async fn parity<O, F, Fut>(scenario: F) -> O
where
    O: PartialEq + Debug,
    F: Fn(Backend) -> Fut,
    Fut: Future<Output = O>,
{
    let shadow = scenario(backend(Kind::Shadow).await).await;
    let grpc = scenario(backend(Kind::Grpc).await).await;
    if shadow != grpc {
        let (a, b) = (format!("{shadow:#?}"), format!("{grpc:#?}"));
        let diverged: Vec<String> = a
            .lines()
            .zip(b.lines())
            .filter(|(x, y)| x != y)
            .map(|(x, y)| format!("shadow: {x}\n  grpc: {y}"))
            .collect();
        panic!(
            "Shadow and live gRPC observations diverged:\n{}",
            diverged.join("\n")
        );
    }
    grpc
}

fn rid(r: &Option<v1::Ref>) -> String {
    r.as_ref().map(|r| r.id.clone()).unwrap_or_default()
}

fn window(page_size: u32, token: &str) -> Option<v1::Window> {
    common::window(page_size, token)
}

async fn subtree_pages(client: &Arc<dyn AkortClient>, page_size: u32) -> Vec<Vec<String>> {
    let mut pages = Vec::new();
    let mut token = String::new();
    loop {
        let page = client
            .list_subtree(v1::ListSubtreeRequest {
                window: window(page_size, &token),
                root_id: AGENT_COORDINATOR.into(),
                min_depth: 0,
                max_depth: 0,
            })
            .await
            .expect("subtree page");
        assert!(
            page.rows.len() <= page_size as usize,
            "no unbounded payload"
        );
        pages.push(page.rows.iter().map(|a| rid(&a.r#ref)).collect());
        assert!(pages.len() <= 126, "cursor never cycles: {:?}", &pages[..3]);
        let info = page.page.expect("page info");
        if !info.has_more {
            return pages;
        }
        token = info.next_page_token;
    }
}

async fn harness_pages(client: &Arc<dyn AkortClient>, page_size: u32) -> Vec<v1::Harness> {
    let mut rows = Vec::new();
    let mut token = String::new();
    loop {
        let page = client
            .list_harnesses(v1::ListHarnessesRequest {
                window: window(page_size, &token),
            })
            .await
            .expect("harness page");
        assert!(page.rows.len() <= page_size as usize);
        rows.extend(page.rows);
        assert!(rows.len() <= 17 * 2, "cursor never cycles");
        let info = page.page.expect("page info");
        if !info.has_more {
            return rows;
        }
        token = info.next_page_token;
    }
}

type MissionRow = (
    String,
    String,
    String,
    String,
    Option<(u64, u64, u64, u64, u64)>,
);

#[derive(Debug, PartialEq)]
struct Bootstrap {
    connection: ConnectionState,
    missions: Vec<MissionRow>,
    agent_count: usize,
    subtree_pages: Vec<Vec<String>>,
    leads: Vec<String>,
    harnesses: Vec<(String, String, Option<i32>)>,
    connected: Vec<String>,
    pools: Vec<(String, String, String, u64)>,
    codex_atlas_accounts: Vec<(String, String, Option<i32>)>,
    pins: (usize, usize, usize),
    open_requests: Vec<(String, bool)>,
    queue: Vec<String>,
    untriaged_map_view: Vec<String>,
    prs: Vec<String>,
    plan_nodes: Vec<String>,
    waves: Vec<(String, u64, u64)>,
    environments: Vec<(String, String)>,
    coordinator_spawns: Vec<(String, String, String)>,
    banner: bool,
}

async fn bootstrap(b: Backend) -> Bootstrap {
    let s = b.store.snapshot();
    let mut missions: Vec<_> = s
        .missions
        .values()
        .map(|m| {
            (
                rid(&m.r#ref),
                m.project_id.clone(),
                m.root_id.clone(),
                m.title.clone(),
                m.counts
                    .map(|c| (c.running, c.waiting, c.needs_you, c.queued, c.done)),
            )
        })
        .collect();
    missions.sort();

    let pages = subtree_pages(&b.client, 7).await;
    let flat: Vec<&String> = pages.iter().flatten().collect();
    let unique: std::collections::BTreeSet<&&String> = flat.iter().collect();
    assert_eq!(flat.len() as u64, LIVE_COURIER_AGENT_COUNT);
    assert_eq!(unique.len(), flat.len(), "cursor pages never repeat a row");
    assert_eq!(flat[0], AGENT_COORDINATOR);
    let leads = b
        .client
        .list_subtree(v1::ListSubtreeRequest {
            window: window(50, ""),
            root_id: AGENT_COORDINATOR.into(),
            min_depth: 1,
            max_depth: 1,
        })
        .await
        .expect("leads")
        .rows
        .iter()
        .map(|a| rid(&a.r#ref))
        .collect();

    let harness_rows = harness_pages(&b.client, 5).await;
    assert_eq!(harness_rows.len(), 17, "17 string-keyed harnesses");
    let connected: Vec<String> = harness_rows
        .iter()
        .filter(|h| h.connection == Some(v1::HarnessConnection::Connected as i32))
        .map(|h| h.harness_key.clone())
        .collect();
    assert_eq!(connected.len(), 7);
    for key in [
        HARNESS_CLAUDE,
        HARNESS_CODEX,
        HARNESS_ANTIGRAVITY,
        HARNESS_OPENCODE,
        "lab-runner",
        "docs-bot",
        HARNESS_LOCAL_V1,
    ] {
        assert!(connected.iter().any(|c| c == key), "{key} connected");
    }
    let harnesses = harness_rows
        .iter()
        .map(|h| (h.harness_key.clone(), h.adapter_key.clone(), h.connection))
        .collect();

    let pools = b
        .client
        .list_pools(v1::ListPoolsRequest {
            window: window(20, ""),
            ..Default::default()
        })
        .await
        .expect("pools")
        .rows
        .into_iter()
        .map(|p| (p.pool_key, p.harness_key, p.label, p.account_count))
        .collect();
    let mut codex_atlas_accounts: Vec<_> = b
        .client
        .list_accounts(v1::ListAccountsRequest {
            window: window(20, ""),
            harness_key: None,
            pool_key: Some(POOL_CODEX_ATLAS.into()),
        })
        .await
        .expect("codex atlas accounts")
        .rows
        .into_iter()
        .map(|a| (rid(&a.r#ref), a.label, a.status))
        .collect();
    codex_atlas_accounts.sort();
    let labels: Vec<&str> = codex_atlas_accounts.iter().map(|a| a.1.as_str()).collect();
    assert_eq!(labels, ["North", "Studio", "Team"]);

    let mut transcript_rows = Vec::new();
    let mut transcript_token = String::new();
    loop {
        let page = b
            .client
            .list_transcript(v1::ListTranscriptRequest {
                window: Some(v1::Window {
                    target: Some(v1::Target {
                        environment_id: ENV_LOCAL.into(),
                        thread_id: Some(THREAD_COORDINATOR.into()),
                        ..Default::default()
                    }),
                    page: Some(v1::PageRequest {
                        page_size: 50,
                        page_token: transcript_token.clone(),
                    }),
                    ..Default::default()
                }),
            })
            .await
            .expect("coordinator transcript");
        transcript_rows.extend(page.rows);
        let info = page.page.expect("transcript page info");
        if !info.has_more {
            break;
        }
        transcript_token = info.next_page_token;
    }
    let coordinator_spawns: Vec<(String, String, String)> = transcript_rows
        .iter()
        .filter_map(|item| match item.body.as_ref() {
            Some(v1::transcript_item::Body::Spawn(spawn)) => Some((
                spawn.child_agent_id.clone(),
                spawn.role_key.clone(),
                spawn.title.clone(),
            )),
            _ => None,
        })
        .collect();

    let snapshot = b.store.snapshot();
    assert_eq!(snapshot.agents.len() as u64, LIVE_COURIER_AGENT_COUNT);
    assert!(snapshot.agents.contains_key(AGENT_COORDINATOR));
    let out = Bootstrap {
        connection: snapshot.connection,
        missions,
        agent_count: snapshot.agents.len(),
        subtree_pages: pages,
        leads,
        harnesses,
        connected,
        pools,
        codex_atlas_accounts,
        pins: (
            snapshot.pins_on(ACCOUNT_NORTH),
            snapshot.pins_on(ACCOUNT_CODEX_TEAM),
            snapshot.pins_on(ACCOUNT_CLAUDE_TEAM),
        ),
        open_requests: snapshot
            .open_requests()
            .iter()
            .map(|r| (rid(&r.r#ref), r.blocking))
            .collect(),
        queue: snapshot
            .queue_view(THREAD_COORDINATOR)
            .into_iter()
            .map(|q| q.item_id)
            .collect(),
        untriaged_map_view: snapshot
            .untriaged(NODE_MAP_VIEW)
            .iter()
            .map(|f| rid(&f.r#ref))
            .collect(),
        prs: snapshot.prs.keys().cloned().collect(),
        plan_nodes: snapshot.plan_nodes.keys().cloned().collect(),
        waves: snapshot
            .waves
            .iter()
            .map(|(id, w)| (id.clone(), w.finished_count, w.required_count))
            .collect(),
        environments: snapshot
            .environments
            .iter()
            .map(|(id, e)| (id.clone(), e.name.clone()))
            .collect(),
        coordinator_spawns,
        banner: snapshot.recovery_banner().is_some(),
    };
    b.close();
    out
}

#[tokio::test]
async fn bootstrap_tree_harnesses_and_pools_match() {
    let seen = parity(bootstrap).await;
    assert_eq!(seen.connection, ConnectionState::Live);
    assert_eq!(seen.missions.len(), 4);
    assert_eq!(seen.leads.len(), 7);
    assert_eq!(seen.pins, (8, 6, 2));
    assert_eq!(seen.untriaged_map_view.len(), 2);
    assert_eq!(seen.queue, ["queue-001", "queue-002"]);
    let spawn_ids: Vec<&str> = seen
        .coordinator_spawns
        .iter()
        .map(|(id, _, _)| id.as_str())
        .collect();
    assert_eq!(
        spawn_ids,
        [
            AGENT_EVENTS,
            AGENT_MAP_VIEW,
            AGENT_ROUTE_REPLAY,
            "agent-geo-fence",
            "agent-tile-cache",
            "agent-ping-schema",
        ]
    );
    assert!(!seen.banner);
}

fn frame_kind(frame: &v1::ServerFrame) -> String {
    use v1::server_frame::Frame;
    match frame.frame.as_ref() {
        Some(Frame::Ready(_)) => "ready".into(),
        Some(Frame::CaughtUp(_)) => "caught_up".into(),
        Some(Frame::Gap(_)) => "gap".into(),
        Some(Frame::Metrics(_)) => "metrics".into(),
        Some(Frame::Delta(delta)) => {
            use v1::event::Change;
            match delta.event.as_ref().and_then(|e| e.change.as_ref()) {
                Some(Change::QueueItem(item)) => format!("delta:queue_item:{}", item.thread_id),
                Some(Change::Receipt(_)) => "delta:receipt".into(),
                other => format!("delta:{}", other.map_or("none", |_| "other")),
            }
        }
        None => "empty".into(),
    }
}

/// Reads frames until `until` matches, skipping metrics; returns the observed kinds and the last frame.
async fn read_until(
    inbound: &mut akort_client::Inbound,
    until: impl Fn(&v1::ServerFrame) -> bool,
) -> (Vec<String>, v1::ServerFrame) {
    let mut kinds = Vec::new();
    loop {
        let frame = within(inbound.next())
            .await
            .expect("stream open")
            .expect("frame");
        let kind = frame_kind(&frame);
        if kind != "metrics" {
            kinds.push(kind);
        }
        if until(&frame) {
            return (kinds, frame);
        }
    }
}

#[derive(Debug, PartialEq)]
struct QueueReplay {
    sync: Vec<String>,
    acked: bool,
    first_phase: v1::ReceiptPhase,
    confirmed: usize,
    replay_phases: (v1::ReceiptPhase, v1::ReceiptPhase),
    replay_identical: bool,
    after_replay: usize,
    lookup_found: bool,
}

async fn queue_and_replay(b: Backend) -> QueueReplay {
    use v1::client_frame::Frame as Out;
    use v1::server_frame::Frame as In;
    let (outbound, rx) = mpsc::channel::<v1::ClientFrame>(8);
    outbound
        .send(v1::ClientFrame {
            frame: Some(Out::Subscribe(v1::SubscribeRequest {
                interest_id: "raw-queue".into(),
                generation: 1,
                target: Some(v1::Target {
                    environment_id: ENV_LOCAL.into(),
                    thread_id: Some(THREAD_COORDINATOR.into()),
                    ..Default::default()
                }),
                collection: Collection::Queue.wire().into(),
                filter: String::new(),
                after_cursor: None,
                stream_epoch: None,
            })),
        })
        .await
        .expect("subscribe");
    let mut inbound = within(b.client.sync_events(ReceiverStream::new(rx)))
        .await
        .expect("sync events");
    let (mut sync, _) =
        read_until(&mut inbound, |f| matches!(f.frame, Some(In::CaughtUp(_)))).await;

    let receipt = b
        .store
        .queue_message(THREAD_COORDINATOR, "Re-run the replay suite")
        .await
        .expect("queue");
    let first_phase = phase(&receipt);
    let (kinds, delta) = read_until(&mut inbound, |f| {
        matches!(&f.frame, Some(In::Delta(d)) if matches!(
            d.event.as_ref().and_then(|e| e.change.as_ref()),
            Some(v1::event::Change::QueueItem(_))
        ))
    })
    .await;
    sync.push(kinds.last().cloned().unwrap_or_default());
    let Some(In::Delta(delta)) = delta.frame else {
        unreachable!("read_until stops on a queue delta")
    };
    let acked = outbound
        .send(v1::ClientFrame {
            frame: Some(Out::Ack(v1::AckFrame {
                cursor: delta.cursor,
                interest_id: delta.interest_id,
                generation: delta.generation,
            })),
        })
        .await
        .is_ok();
    let s = until(&b.store, |s| {
        s.queue_view(THREAD_COORDINATOR)
            .iter()
            .filter(|q| !q.tentative)
            .count()
            == 3
            && s.pending.is_empty()
    })
    .await;
    let confirmed = s.queue_view(THREAD_COORDINATOR).len();

    let message_ref = b
        .store
        .stage(
            v1::StagePurpose::MessageBody,
            b"Summarize the reconnect fix".to_vec(),
        )
        .await
        .expect("stage body");
    let request = v1::QueueRequest {
        meta: Some(v1::CommandMeta {
            client_request_id: akort_proto::new_request_id(),
            target: Some(v1::Target {
                environment_id: ENV_LOCAL.into(),
                thread_id: Some(THREAD_COORDINATOR.into()),
                entity_id: Some(AGENT_COORDINATOR.into()),
                ..Default::default()
            }),
            expected_revision: 0,
            device_id: common::DEVICE.into(),
        }),
        message_ref: Some(message_ref),
    };
    let once = b.client.queue(request.clone()).await.expect("queue once");
    let twice = b.client.queue(request.clone()).await.expect("queue replay");
    let lookup = b
        .store
        .receipt(v1::ReceiptQuery {
            environment_id: ENV_LOCAL.into(),
            device_id: common::DEVICE.into(),
            client_request_id: once.client_request_id.clone(),
        })
        .await
        .expect("receipt lookup");
    let s = until(&b.store, |s| {
        s.queue_view(THREAD_COORDINATOR)
            .iter()
            .filter(|q| !q.tentative)
            .count()
            >= 4
    })
    .await;
    let listed = b
        .client
        .list_queue(v1::ListQueueRequest {
            window: Some(v1::Window {
                target: Some(v1::Target {
                    environment_id: ENV_LOCAL.into(),
                    thread_id: Some(THREAD_COORDINATOR.into()),
                    ..Default::default()
                }),
                page: Some(v1::PageRequest {
                    page_size: 50,
                    page_token: String::new(),
                }),
                ..Default::default()
            }),
        })
        .await
        .expect("list queue")
        .rows
        .len();
    assert_eq!(
        listed,
        s.queue_view(THREAD_COORDINATOR).len(),
        "store and server agree after the replay"
    );
    drop(outbound);
    let out = QueueReplay {
        sync,
        acked,
        first_phase,
        confirmed,
        replay_phases: (phase(&once), phase(&twice)),
        replay_identical: once == twice,
        after_replay: listed,
        lookup_found: lookup.lookup == Some(v1::receipt_lookup::Lookup::Receipt(once.clone())),
    };
    b.close();
    out
}

#[tokio::test]
async fn queue_message_commits_and_replays_one_receipt() {
    let seen = parity(queue_and_replay).await;
    assert_eq!(
        seen.sync,
        ["ready", "caught_up", "delta:queue_item:thread-coordinator"]
    );
    assert!(seen.acked);
    assert_eq!(seen.first_phase, v1::ReceiptPhase::Completed);
    assert_eq!(seen.confirmed, 3);
    assert!(
        seen.replay_identical,
        "a replayed client_request_id returns the same receipt"
    );
    assert_eq!(
        seen.after_replay, 4,
        "the replay never duplicates the queue entry"
    );
    assert!(seen.lookup_found);
}

async fn gate_reasons(b: &Backend) -> (bool, Vec<String>) {
    let gate = b.store.lane_gate(NODE_MAP_VIEW).await.expect("lane gate");
    let mut reasons: Vec<String> = b
        .client
        .list_blockers(v1::ListBlockersRequest {
            window: window(50, ""),
            blockers: gate.blockers_ref.clone(),
        })
        .await
        .expect("blockers")
        .rows
        .into_iter()
        .map(|blocker| blocker.reason_code)
        .collect();
    reasons.sort();
    assert_eq!(gate.blocker_count, reasons.len() as u64);
    (gate.eligible, reasons)
}

async fn defer(b: &Backend, finding_id: &str) -> v1::Receipt {
    let s = b.store.snapshot();
    let finding = &s.findings[finding_id];
    b.store
        .submit(Command::TriageFinding(v1::TriageFindingRequest {
            meta: Some(v1::CommandMeta {
                client_request_id: String::new(),
                target: Some(v1::Target {
                    environment_id: ENV_LOCAL.into(),
                    node_id: Some(finding.lane_id.clone()),
                    entity_id: Some(finding_id.into()),
                    ..Default::default()
                }),
                expected_revision: finding.r#ref.as_ref().map_or(0, |r| r.revision),
                device_id: common::DEVICE.into(),
            }),
            disposition: Some(v1::TriageDisposition::Deferred as i32),
            reason: Some("ships with the reconnect rewrite".into()),
            revisit_when: Some("reconnect rewrite lands".into()),
            assignee: None,
            prerequisite: None,
        }))
        .await
        .expect("triage")
}

type Step = (
    usize,
    (bool, Vec<String>),
    v1::ReceiptPhase,
    Option<v1::IssueCode>,
);

#[derive(Debug, PartialEq)]
struct TriageGate {
    steps: Vec<Step>,
    triage: Vec<v1::ReceiptPhase>,
    green: (bool, Vec<String>),
    landed: bool,
}

async fn triage_gate(b: Backend) -> TriageGate {
    let mut steps = Vec::new();
    let mut triage = Vec::new();
    let step = async |b: &Backend| -> Step {
        let untriaged = b.store.snapshot().untriaged(NODE_MAP_VIEW).len();
        let gate = gate_reasons(b).await;
        let land = b
            .store
            .land_lane(NODE_MAP_VIEW, HEAD_248)
            .await
            .expect("land");
        (untriaged, gate, phase(&land), issue_code(&land))
    };
    steps.push(step(&b).await);
    for (index, finding) in [FOLLOW_UP_RECONNECT_TIMER, FOLLOW_UP_REPLAY_TEST]
        .into_iter()
        .enumerate()
    {
        triage.push(phase(&defer(&b, finding).await));
        until(&b.store, move |s| {
            s.untriaged(NODE_MAP_VIEW).len() == 1 - index
        })
        .await;
        steps.push(step(&b).await);
    }
    b.check_green(PR_248, CHECK_REPLAY_KEEPS_MARKER).await;
    let green = gate_reasons(&b).await;
    let landed = b
        .store
        .land_lane(NODE_MAP_VIEW, HEAD_248)
        .await
        .expect("land green");
    let out = TriageGate {
        steps,
        triage,
        green,
        landed: phase(&landed) != v1::ReceiptPhase::Rejected,
    };
    b.close();
    out
}

#[tokio::test]
async fn review_follow_ups_gate_land_lane_until_triaged_and_green() {
    let seen = parity(triage_gate).await;
    let untriaged: Vec<usize> = seen.steps.iter().map(|s| s.0).collect();
    assert_eq!(untriaged, [2, 1, 0]);
    let triage_blockers: Vec<usize> = seen
        .steps
        .iter()
        .map(|s| s.1.1.iter().filter(|r| *r == "untriaged_follow_up").count())
        .collect();
    assert_eq!(triage_blockers, [2, 1, 0]);
    for (_, (eligible, reasons), land, issue) in &seen.steps {
        assert!(!eligible);
        assert!(
            reasons.iter().any(|r| r == "check_failed"),
            "failing check still gates"
        );
        assert_eq!(
            (*land, *issue),
            (v1::ReceiptPhase::Rejected, Some(v1::IssueCode::GateBlocked))
        );
    }
    assert_eq!(seen.triage, [v1::ReceiptPhase::Completed; 2]);
    assert_eq!(seen.green, (true, vec![]));
    assert!(seen.landed);
}

type AccountView = (Option<i32>, Option<i32>);

#[derive(Debug, PartialEq)]
struct Drain {
    draining: (v1::ReceiptPhase, AccountView, usize, Vec<(String, u64)>),
    reactivated: (v1::ReceiptPhase, AccountView, usize),
}

fn north_pins(s: &StoreSnapshot) -> Vec<(String, u64)> {
    s.pins
        .values()
        .filter(|p| p.account_key == ACCOUNT_NORTH)
        .map(|p| (p.agent_id.clone(), p.generation))
        .collect()
}

async fn drain_and_reactivate(b: Backend) -> Drain {
    use v1::AccountLifecycleStatus::{AccountStatusActive, AccountStatusDraining};
    let pins_before = north_pins(&b.store.snapshot());
    let view = |s: &StoreSnapshot| {
        let account = &s.accounts[ACCOUNT_NORTH];
        (account.status, account.pending_status)
    };
    let drained = b
        .store
        .set_account_status(
            HARNESS_CODEX,
            ACCOUNT_NORTH,
            AccountStatusDraining,
            v1::AccountDrainPolicy::AccountDrainKeepPins,
        )
        .await
        .expect("drain");
    let s = until(&b.store, |s| {
        s.accounts[ACCOUNT_NORTH].status == Some(AccountStatusDraining as i32)
            && s.pending.is_empty()
    })
    .await;
    let pins = north_pins(&s);
    assert_eq!(
        pins, pins_before,
        "keep-pins drain preserves prompt-cache affinity"
    );
    let draining = (phase(&drained), view(&s), s.pins_on(ACCOUNT_NORTH), pins);

    let active = b
        .store
        .set_account_status(
            HARNESS_CODEX,
            ACCOUNT_NORTH,
            AccountStatusActive,
            v1::AccountDrainPolicy::AccountDrainKeepPins,
        )
        .await
        .expect("reactivate");
    let s = until(&b.store, |s| {
        s.accounts[ACCOUNT_NORTH].status == Some(AccountStatusActive as i32) && s.pending.is_empty()
    })
    .await;
    let out = Drain {
        draining,
        reactivated: (phase(&active), view(&s), s.pins_on(ACCOUNT_NORTH)),
    };
    b.close();
    out
}

#[tokio::test]
async fn keep_pins_drain_preserves_pins_and_reactivation_restores_eligibility() {
    use v1::AccountLifecycleStatus::{AccountStatusActive, AccountStatusDraining};
    let seen = parity(drain_and_reactivate).await;
    assert_eq!(seen.draining.0, v1::ReceiptPhase::Completed);
    assert_eq!(seen.draining.1, (Some(AccountStatusDraining as i32), None));
    assert_eq!(seen.draining.2, 8);
    assert_eq!(seen.reactivated.0, v1::ReceiptPhase::Completed);
    assert_eq!(seen.reactivated.1, (Some(AccountStatusActive as i32), None));
    assert_eq!(seen.reactivated.2, 8);
}

#[derive(Debug, PartialEq)]
struct Recovery {
    opened: (u64, u64),
    delayed_remaining: u64,
    final_remaining: u64,
    cleared: bool,
    reopened_after_delayed_page: bool,
    reopened_after_refresh: bool,
    monotonic: bool,
    client_outcome: Option<i32>,
}

async fn recovery_banner(b: Backend) -> Recovery {
    b.recovery_pause(&[AGENT_CLIENT, AGENT_QUALITY]).await;
    let s = until(&b.store, |s| s.recovery_banner().is_some()).await;
    let banner = s.recovery_banner().expect("banner");
    let id = banner.recovery_id.clone();
    let opened_revision = s.recovery_batches[&id].revision;

    let delayed = b
        .client
        .resume_all(v1::ResumeAllRequest {
            recovery_id: id.clone(),
            lead_ids: vec![AGENT_CLIENT.into()],
            idempotency_key: akort_proto::new_request_id(),
        })
        .await
        .expect("delayed attempt");
    let last = b
        .store
        .resume_all(&id, vec![AGENT_QUALITY.into()])
        .await
        .expect("resume");
    let batch_id = id.clone();
    let s = until(&b.store, move |s| {
        s.recovery_batches
            .get(&batch_id)
            .is_some_and(|batch| batch.unresolved_count == 0)
    })
    .await;
    let cleared_revision = s.recovery_batches[&id].revision;
    let cleared = s.recovery_banner().is_none();

    b.store.merge_resume_outcomes(&delayed);
    let after_delayed = b.store.snapshot();
    b.store.refresh_recovery().await.expect("refresh");
    let after_refresh = b.store.snapshot();
    let out = Recovery {
        opened: (banner.unresolved_count, banner.total_leads),
        delayed_remaining: delayed.remaining_unresolved,
        final_remaining: last.remaining_unresolved,
        cleared,
        reopened_after_delayed_page: after_delayed.recovery_banner().is_some(),
        reopened_after_refresh: after_refresh.recovery_banner().is_some(),
        monotonic: opened_revision < cleared_revision
            && after_refresh.recovery_batches[&id].revision >= cleared_revision,
        client_outcome: after_delayed
            .recovery_outcomes
            .get(&(id.clone(), AGENT_CLIENT.to_owned()))
            .and_then(|o| o.status),
    };
    b.close();
    out
}

#[tokio::test]
async fn cleared_recovery_banner_never_reopens_from_a_delayed_attempt_page() {
    let seen = parity(recovery_banner).await;
    assert_eq!(seen.opened, (2, 2));
    assert_eq!(
        seen.delayed_remaining, 1,
        "the delayed page still reports one unresolved lead"
    );
    assert_eq!(seen.final_remaining, 0);
    assert!(seen.cleared);
    assert!(!seen.reopened_after_delayed_page);
    assert!(!seen.reopened_after_refresh);
    assert!(seen.monotonic, "RecoveryBatch.revision only moves forward");
    assert_eq!(
        seen.client_outcome,
        Some(v1::RecoveryOutcomeStatus::RecoveryOutcomeResumed as i32)
    );
}

#[tokio::test]
async fn unreachable_grpc_is_a_transport_error_never_a_shadow_fallback() {
    let port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let mode = BackendMode::parse(&format!("grpc://127.0.0.1:{port}")).expect("flag");
    assert!(matches!(mode, BackendMode::Grpc { .. }));
    let connected = connect(mode).await.expect("lazy connect");
    assert!(
        connected.shadow.is_none(),
        "no Shadow controls in gRPC mode"
    );
    let error = connected
        .client
        .list_missions(v1::ListMissionsRequest {
            window: window(10, ""),
        })
        .await
        .expect_err("down daemon must fail");
    assert!(error.is_transport(), "{error:?}");

    let store = AkortStore::new(connected.client.clone(), scope());
    store.open_environment_interest();
    store.start();
    let receipt = store.queue_message(THREAD_COORDINATOR, "never lands").await;
    assert!(
        matches!(receipt, Err(ref e) if e.is_transport()),
        "{receipt:?}"
    );
    let s = store.snapshot();
    assert_ne!(s.connection, ConnectionState::Live);
    assert!(
        s.missions.is_empty() && s.agents.is_empty(),
        "no Atlas data appears"
    );
    store.close();
}

#[tokio::test]
async fn shutdown_drains_cleanly_and_later_calls_fail_without_fallback() {
    let b = backend(Kind::Grpc).await;
    assert_eq!(b.kind, Kind::Grpc);
    let missions = b.store.snapshot().missions.len();
    assert_eq!(missions, 4);
    let Backend {
        client,
        store,
        driver,
        ..
    } = b;
    store.close();
    let Driver::Live(mut live) = driver else {
        unreachable!("gRPC backend carries a live daemon")
    };
    live.shutdown().await.expect("clean shutdown");
    let error: ClientError = client
        .list_missions(v1::ListMissionsRequest {
            window: window(10, ""),
        })
        .await
        .expect_err("stopped daemon must fail");
    assert!(error.is_transport(), "{error:?}");
}

#[derive(Debug, PartialEq)]
struct StagedCommands {
    policy_phase: v1::ReceiptPhase,
    chain_entry_count: u64,
    entry_routes: Vec<Option<v1::RouteTarget>>,
    send_accepted: bool,
    transcript_texts: Vec<String>,
}

async fn staged_fallback_and_send(b: Backend) -> StagedCommands {
    use v1::RouteExecutionMode::{LocalExecution, RemoteInferenceLocalExecution};
    let policy_id = "policy-seam-staged";
    let primary = v1::RouteTarget {
        environment_id: ENV_LOCAL.into(),
        harness_key: HARNESS_CLAUDE.into(),
        model_key: MODEL_CLAUDE_OPUS.into(),
        pool_key: POOL_CLAUDE.into(),
        effort_key: None,
        execution_mode: Some(LocalExecution as i32),
    };
    let entries = vec![
        v1::FallbackEntry {
            r#ref: None,
            ordinal: 1,
            route: Some(v1::RouteTarget {
                environment_id: ENV_LOCAL.into(),
                harness_key: HARNESS_CODEX.into(),
                model_key: MODEL_GPT5.into(),
                pool_key: POOL_CODEX_ATLAS.into(),
                effort_key: None,
                execution_mode: Some(LocalExecution as i32),
            }),
            trigger_override: None,
        },
        v1::FallbackEntry {
            r#ref: None,
            ordinal: 2,
            route: Some(v1::RouteTarget {
                environment_id: ENV_STUDIO.into(),
                harness_key: HARNESS_LOCAL_V1.into(),
                model_key: MODEL_QWEN.into(),
                pool_key: POOL_STUDIO_GPU.into(),
                effort_key: None,
                execution_mode: Some(RemoteInferenceLocalExecution as i32),
            }),
            trigger_override: None,
        },
    ];
    let policy = v1::FallbackPolicy {
        r#ref: Some(v1::Ref {
            kind: "policies".into(),
            id: policy_id.into(),
            revision: 0,
            environment_id: ENV_LOCAL.into(),
        }),
        scope: Some(v1::fallback_policy::Scope::RoleKey(ROLE_PROBE.into())),
        primary: Some(primary),
        chain: None,
        trigger: Some(v1::FallbackTrigger {
            on_macro_quota: true,
            on_provider_outage_after_secs: Some(300),
            on_model_error: true,
            on_offline_use_local: true,
        }),
        failback: Some(v1::FailbackPolicy::FailbackNextTurn as i32),
    };
    let policy_receipt = b
        .store
        .set_fallback_policy(policy, entries)
        .await
        .expect("set fallback policy with staged entries");
    let policies = b
        .client
        .list_policies(v1::ListPoliciesRequest {
            window: window(50, ""),
        })
        .await
        .expect("list policies");
    let stored = policies
        .rows
        .iter()
        .find(|p| rid(&p.r#ref) == policy_id)
        .expect("stored policy");
    let chain = stored.chain.as_ref().expect("fallback chain");
    let chain_id = rid(&chain.r#ref);
    let listed_entries = b
        .client
        .list_fallback_entries(v1::ListFallbackEntriesRequest {
            window: window(50, ""),
            chain_id,
        })
        .await
        .expect("list fallback entries");
    let entry_routes: Vec<Option<v1::RouteTarget>> = listed_entries
        .rows
        .into_iter()
        .map(|entry| entry.route)
        .collect();

    let thread_id = "thread-route-replay";
    let body = "Verify staged transcript body text";
    let send_receipt = b
        .store
        .send_message(thread_id, body)
        .await
        .expect("send staged message");
    let transcript = b
        .client
        .list_transcript(v1::ListTranscriptRequest {
            window: Some(v1::Window {
                target: Some(v1::Target {
                    environment_id: ENV_LOCAL.into(),
                    thread_id: Some(thread_id.into()),
                    ..Default::default()
                }),
                page: Some(v1::PageRequest {
                    page_size: 50,
                    page_token: String::new(),
                }),
                ..Default::default()
            }),
        })
        .await
        .expect("list transcript after send");
    let transcript_texts: Vec<String> = transcript
        .rows
        .into_iter()
        .filter_map(|item| match item.body {
            Some(v1::transcript_item::Body::Text(seg)) => Some(seg.text),
            _ => None,
        })
        .collect();

    let out = StagedCommands {
        policy_phase: phase(&policy_receipt),
        chain_entry_count: chain.entry_count,
        entry_routes,
        send_accepted: phase(&send_receipt) != v1::ReceiptPhase::Rejected,
        transcript_texts,
    };
    b.close();
    out
}

#[tokio::test]
async fn staged_fallback_policy_and_send_body_match() {
    let seen = parity(staged_fallback_and_send).await;
    assert_eq!(seen.policy_phase, v1::ReceiptPhase::Completed);
    assert_eq!(seen.chain_entry_count, 2);
    assert_eq!(seen.entry_routes.len(), 2);
    assert!(seen.send_accepted);
    assert_eq!(
        seen.transcript_texts,
        ["Verify staged transcript body text"]
    );
}

#[tokio::test]
async fn store_compact_plan_stages_selections_over_the_inline_limit() {
    let b = backend(Kind::Grpc).await;
    let Driver::Live(live) = &b.driver else {
        unreachable!("gRPC backend")
    };
    let daemon = live.daemon.clone();
    let total = akort_client::INLINE_COMPACT_SELECTION + 88;
    let lanes: Vec<String> = (0..total).map(|i| format!("bulk-{i:05}")).collect();
    let seeded = lanes.clone();
    daemon
        .host(move |tx| {
            for id in seeded {
                tx.internal().nodes.insert(
                    id.clone(),
                    akort_daemon::state::NodeMeta {
                        mission_id: MISSION_LIVE.into(),
                        done: true,
                        repo_id: "atlas-app".into(),
                        attestation: None,
                    },
                );
                tx.put(v1::PlanNode {
                    id,
                    kind: Some(v1::PlanNodeKind::Lane as i32),
                    revision: 1,
                    ..Default::default()
                });
            }
            Ok(())
        })
        .await
        .expect("host")
        .expect("seed lanes");
    let staged_selections = || {
        let daemon = daemon.clone();
        async move {
            daemon
                .query_ledger(|conn| {
                    Ok(conn.query_row(
                        "SELECT COUNT(*) FROM staged_batches WHERE purpose = ?1",
                        [v1::StagePurpose::PlanCompactSelection as i32],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .await
                .expect("count staged selections")
        }
    };
    let precondition = |id: &String| v1::NodeRevisionPrecondition {
        node_id: id.clone(),
        expected_revision: 1,
    };

    let small = within(b.store.compact_plan(
        "milestone-small",
        lanes[..2].iter().map(precondition).collect(),
    ))
    .await
    .expect("inline compact");
    assert_ne!(phase(&small), v1::ReceiptPhase::Rejected);
    assert_eq!(staged_selections().await, 0, "small selections stay inline");

    let large = within(b.store.compact_plan(
        "milestone-large",
        lanes[2..].iter().map(precondition).collect(),
    ))
    .await
    .expect("staged compact");
    assert_ne!(phase(&large), v1::ReceiptPhase::Rejected, "{large:?}");
    assert_eq!(staged_selections().await, 1, "large selections are staged");
    let archived = daemon
        .query_ledger(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM archived_plan_nodes WHERE milestone_id = 'milestone-large'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .expect("archived");
    assert_eq!(archived as usize, total - 2);
    b.close();
}

#[derive(Debug, PartialEq)]
struct ScopeRejections {
    send_mismatched_target: Option<v1::IssueCode>,
    send_mismatched_mission: Option<v1::IssueCode>,
    send_cross_mission_batch: Option<v1::IssueCode>,
    send_spoofed_target: Option<v1::IssueCode>,
    send_cross_target: Option<v1::IssueCode>,
    send_wrong_purpose: Option<v1::IssueCode>,
    queue_mismatched_target: Option<v1::IssueCode>,
    queue_mismatched_mission: Option<v1::IssueCode>,
    queue_cross_mission_batch: Option<v1::IssueCode>,
    queue_spoofed_target: Option<v1::IssueCode>,
    queue_cross_target: Option<v1::IssueCode>,
    queue_wrong_purpose: Option<v1::IssueCode>,
    edit_mismatched_entity: Option<v1::IssueCode>,
    edit_mismatched_thread: Option<v1::IssueCode>,
    edit_mismatched_mission: Option<v1::IssueCode>,
    edit_cross_target: Option<v1::IssueCode>,
    edit_spoofed_target: Option<v1::IssueCode>,
    edit_wrong_purpose: Option<v1::IssueCode>,
    edit_canonical_accepted: bool,
    edit_env_wide_accepted: bool,
}

async fn queue_and_edit_queue_scope_rejections(b: Backend) -> ScopeRejections {
    let snapshot = b.store.snapshot();
    let client_thread = snapshot
        .agents
        .get(AGENT_CLIENT)
        .expect("client agent")
        .thread_id
        .clone();
    let idle_thread = snapshot
        .agents
        .get(AGENT_ROUTE_REPLAY)
        .expect("idle agent")
        .thread_id
        .clone();
    let base_target = || v1::Target {
        environment_id: ENV_LOCAL.into(),
        ..Default::default()
    };
    let thread_target = |agent: &str, thread: &str| v1::Target {
        entity_id: Some(agent.into()),
        thread_id: Some(thread.into()),
        ..base_target()
    };
    let canonical_thread_target = |mission_id: &str, agent: &str, thread: &str| v1::Target {
        mission_id: Some(mission_id.into()),
        ..thread_target(agent, thread)
    };
    let coordinator = thread_target(AGENT_COORDINATOR, THREAD_COORDINATOR);
    let canonical_coordinator =
        canonical_thread_target(MISSION_LIVE, AGENT_COORDINATOR, THREAD_COORDINATOR);
    let client = thread_target(AGENT_CLIENT, &client_thread);
    let canonical_client = canonical_thread_target(MISSION_LIVE, AGENT_CLIENT, &client_thread);
    let idle = thread_target(AGENT_ROUTE_REPLAY, &idle_thread);
    let canonical_idle = canonical_thread_target(MISSION_LIVE, AGENT_ROUTE_REPLAY, &idle_thread);
    let wrong_mission_idle =
        canonical_thread_target(MISSION_SEARCH, AGENT_ROUTE_REPLAY, &idle_thread);
    let wrong_mission_coord =
        canonical_thread_target(MISSION_SEARCH, AGENT_COORDINATOR, THREAD_COORDINATOR);
    let spoofed_idle = v1::Target {
        node_id: Some("node-spoof".into()),
        ..idle.clone()
    };
    let spoofed_coord = v1::Target {
        node_id: Some("node-spoof".into()),
        ..coordinator.clone()
    };

    let stage = |purpose: v1::StagePurpose, target: v1::Target, text: &str| {
        let store = b.store.clone();
        let bytes = text.as_bytes().to_vec();
        async move {
            store
                .stage_for(purpose, target, bytes)
                .await
                .expect("stage batch")
        }
    };

    let for_coordinator = stage(
        v1::StagePurpose::MessageBody,
        canonical_coordinator.clone(),
        "for coordinator",
    )
    .await;
    let for_client = stage(
        v1::StagePurpose::MessageBody,
        canonical_client,
        "for client",
    )
    .await;
    let for_wrong_mission_idle = stage(
        v1::StagePurpose::MessageBody,
        wrong_mission_idle.clone(),
        "for search mission idle",
    )
    .await;
    let for_wrong_mission_coord = stage(
        v1::StagePurpose::MessageBody,
        wrong_mission_coord.clone(),
        "for search mission coord",
    )
    .await;
    let for_spoofed_idle = stage(
        v1::StagePurpose::MessageBody,
        spoofed_idle.clone(),
        "spoofed idle",
    )
    .await;
    let for_spoofed_coord = stage(
        v1::StagePurpose::MessageBody,
        spoofed_coord.clone(),
        "spoofed coord",
    )
    .await;
    let wrong_purpose_coord = stage(
        v1::StagePurpose::Config,
        canonical_coordinator,
        "wrong purpose",
    )
    .await;
    let wrong_purpose_idle = stage(
        v1::StagePurpose::Config,
        canonical_idle,
        "wrong purpose idle",
    )
    .await;

    let send_mismatched = b
        .client
        .send(v1::SendRequest {
            meta: common::meta(thread_target(AGENT_ROUTE_REPLAY, &client_thread), 0),
            message_ref: Some(for_client.clone()),
        })
        .await
        .expect("send mismatched");
    let send_mismatched_mission = b
        .client
        .send(v1::SendRequest {
            meta: common::meta(wrong_mission_idle, 0),
            message_ref: Some(for_wrong_mission_idle.clone()),
        })
        .await
        .expect("send mismatched mission");
    let send_cross_mission_batch = b
        .client
        .send(v1::SendRequest {
            meta: common::meta(idle.clone(), 0),
            message_ref: Some(for_wrong_mission_idle),
        })
        .await
        .expect("send cross mission batch");
    let send_spoofed = b
        .client
        .send(v1::SendRequest {
            meta: common::meta(spoofed_idle, 0),
            message_ref: Some(for_spoofed_idle),
        })
        .await
        .expect("send spoofed target");
    let send_cross = b
        .client
        .send(v1::SendRequest {
            meta: common::meta(idle.clone(), 0),
            message_ref: Some(for_coordinator.clone()),
        })
        .await
        .expect("send cross target");
    let send_wrong = b
        .client
        .send(v1::SendRequest {
            meta: common::meta(idle, 0),
            message_ref: Some(wrong_purpose_idle),
        })
        .await
        .expect("send wrong purpose");

    let queue_mismatched = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(thread_target(AGENT_COORDINATOR, &client_thread), 0),
            message_ref: Some(for_coordinator.clone()),
        })
        .await
        .expect("queue mismatched");
    let queue_mismatched_mission = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(wrong_mission_coord, 0),
            message_ref: Some(for_wrong_mission_coord.clone()),
        })
        .await
        .expect("queue mismatched mission");
    let queue_cross_mission_batch = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(coordinator.clone(), 0),
            message_ref: Some(for_wrong_mission_coord),
        })
        .await
        .expect("queue cross mission batch");
    let queue_spoofed = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(spoofed_coord, 0),
            message_ref: Some(for_spoofed_coord),
        })
        .await
        .expect("queue spoofed target");
    let queue_cross = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(client, 0),
            message_ref: Some(for_coordinator.clone()),
        })
        .await
        .expect("queue cross target");
    let queue_wrong = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(coordinator.clone(), 0),
            message_ref: Some(wrong_purpose_coord),
        })
        .await
        .expect("queue wrong purpose");

    let queued = b
        .client
        .queue(v1::QueueRequest {
            meta: common::meta(coordinator, 0),
            message_ref: Some(for_coordinator),
        })
        .await
        .expect("queue valid");
    assert_ne!(phase(&queued), v1::ReceiptPhase::Rejected);
    let item_ref = queued.result.expect("queued ref");
    let item_id = item_ref.id.clone();
    let mut rev = item_ref.revision;

    let edit_req = |target: v1::Target, expected_rev: u64, message: v1::Ref| v1::EditQueueRequest {
        meta: common::meta(target, expected_rev),
        item_id: item_id.clone(),
        edit: Some(v1::edit_queue_request::Edit::ReplaceMessageRef(message)),
        before_id: None,
    };
    let item_target = v1::Target {
        entity_id: Some(item_id.clone()),
        thread_id: Some(THREAD_COORDINATOR.into()),
        ..base_target()
    };
    let canonical_item_target = v1::Target {
        mission_id: Some(MISSION_LIVE.into()),
        thread_id: Some(THREAD_COORDINATOR.into()),
        entity_id: Some(item_id.clone()),
        ..base_target()
    };
    let env_wide = stage(v1::StagePurpose::MessageBody, base_target(), "env wide").await;
    let for_item = stage(
        v1::StagePurpose::MessageBody,
        canonical_item_target.clone(),
        "for item",
    )
    .await;
    let wrong_purpose_item = stage(
        v1::StagePurpose::Config,
        canonical_item_target,
        "wrong item",
    )
    .await;
    let spoofed_scope = v1::Target {
        node_id: Some("node-spoof".into()),
        ..base_target()
    };
    let for_spoof = stage(
        v1::StagePurpose::MessageBody,
        spoofed_scope.clone(),
        "smuggled",
    )
    .await;

    let edit_mismatched_entity = b
        .client
        .edit_queue(edit_req(
            v1::Target {
                entity_id: Some("queue-other".into()),
                thread_id: Some(THREAD_COORDINATOR.into()),
                ..base_target()
            },
            rev,
            env_wide.clone(),
        ))
        .await
        .expect("edit mismatched entity");
    let edit_mismatched_thread = b
        .client
        .edit_queue(edit_req(
            v1::Target {
                entity_id: Some(item_id.clone()),
                thread_id: Some(client_thread),
                ..base_target()
            },
            rev,
            env_wide.clone(),
        ))
        .await
        .expect("edit mismatched thread");
    let edit_mismatched_mission = b
        .client
        .edit_queue(edit_req(
            v1::Target {
                mission_id: Some(MISSION_SEARCH.into()),
                entity_id: Some(item_id.clone()),
                thread_id: Some(THREAD_COORDINATOR.into()),
                ..base_target()
            },
            rev,
            env_wide.clone(),
        ))
        .await
        .expect("edit mismatched mission");
    let edit_cross = b
        .client
        .edit_queue(edit_req(item_target.clone(), rev, for_client))
        .await
        .expect("edit cross target");
    let edit_spoofed = b
        .client
        .edit_queue(edit_req(spoofed_scope, rev, for_spoof))
        .await
        .expect("edit spoofed target");
    let edit_wrong = b
        .client
        .edit_queue(edit_req(item_target.clone(), rev, wrong_purpose_item))
        .await
        .expect("edit wrong purpose");

    let edit_canonical = b
        .client
        .edit_queue(edit_req(item_target.clone(), rev, for_item))
        .await
        .expect("edit canonical");
    if let Some(r) = edit_canonical.result.as_ref() {
        rev = r.revision;
    }
    let edit_env_wide = b
        .client
        .edit_queue(edit_req(item_target, rev, env_wide))
        .await
        .expect("edit env wide");

    let out = ScopeRejections {
        send_mismatched_target: issue_code(&send_mismatched),
        send_mismatched_mission: issue_code(&send_mismatched_mission),
        send_cross_mission_batch: issue_code(&send_cross_mission_batch),
        send_spoofed_target: issue_code(&send_spoofed),
        send_cross_target: issue_code(&send_cross),
        send_wrong_purpose: issue_code(&send_wrong),
        queue_mismatched_target: issue_code(&queue_mismatched),
        queue_mismatched_mission: issue_code(&queue_mismatched_mission),
        queue_cross_mission_batch: issue_code(&queue_cross_mission_batch),
        queue_spoofed_target: issue_code(&queue_spoofed),
        queue_cross_target: issue_code(&queue_cross),
        queue_wrong_purpose: issue_code(&queue_wrong),
        edit_mismatched_entity: issue_code(&edit_mismatched_entity),
        edit_mismatched_thread: issue_code(&edit_mismatched_thread),
        edit_mismatched_mission: issue_code(&edit_mismatched_mission),
        edit_cross_target: issue_code(&edit_cross),
        edit_spoofed_target: issue_code(&edit_spoofed),
        edit_wrong_purpose: issue_code(&edit_wrong),
        edit_canonical_accepted: phase(&edit_canonical) != v1::ReceiptPhase::Rejected,
        edit_env_wide_accepted: phase(&edit_env_wide) != v1::ReceiptPhase::Rejected,
    };
    b.close();
    out
}

#[tokio::test]
async fn queue_and_edit_queue_scope_rejections_match() {
    let seen = parity(queue_and_edit_queue_scope_rejections).await;
    assert_eq!(
        seen.send_mismatched_target,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.send_mismatched_mission,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.send_cross_mission_batch,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.send_spoofed_target,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.send_cross_target,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.send_wrong_purpose,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.queue_mismatched_target,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.queue_mismatched_mission,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.queue_cross_mission_batch,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.queue_spoofed_target,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.queue_cross_target,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.queue_wrong_purpose,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.edit_mismatched_entity,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.edit_mismatched_thread,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.edit_mismatched_mission,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert_eq!(
        seen.edit_cross_target,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.edit_spoofed_target,
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        seen.edit_wrong_purpose,
        Some(v1::IssueCode::InvalidArgument)
    );
    assert!(seen.edit_canonical_accepted);
    assert!(seen.edit_env_wide_accepted);
}

#[derive(Debug, PartialEq)]
struct HandoffReceipts {
    first_prepare: (v1::ReceiptPhase, u64, Option<v1::Ref>),
    second_prepare: (v1::ReceiptPhase, u64, Option<v1::Ref>),
    unacked_after_reprepare: (v1::ReceiptPhase, Option<v1::IssueCode>, Option<v1::Ref>),
    committed_handoff: (v1::ReceiptPhase, u64, Option<v1::Ref>),
}

async fn handoff_prepare_and_commit_receipt_revisions(b: Backend) -> HandoffReceipts {
    let mission_target = || v1::Target {
        environment_id: ENV_LOCAL.into(),
        mission_id: Some(MISSION_LIVE.into()),
        ..Default::default()
    };
    let prepare_target = || v1::Target {
        entity_id: Some(ENV_STUDIO.into()),
        ..mission_target()
    };
    let mut rev = b
        .store
        .snapshot()
        .missions
        .get(MISSION_LIVE)
        .and_then(|m| m.r#ref.as_ref())
        .map_or(0, |r| r.revision);

    let pause1 = b
        .client
        .pause_tree(v1::PauseTreeRequest {
            meta: common::meta(mission_target(), rev),
        })
        .await
        .expect("pause 1");
    assert_eq!(phase(&pause1), v1::ReceiptPhase::Completed);
    rev = pause1.result.as_ref().expect("pause 1 ref").revision;
    let ckpt1 = b.mission_checkpoint(MISSION_LIVE).expect("checkpoint 1");

    let prep1 = b
        .client
        .prepare_transfer(v1::PrepareTransferRequest {
            meta: common::meta(prepare_target(), 1),
            transfer_ref: Some(ckpt1),
        })
        .await
        .expect("prepare 1");
    let handoff_id = prep1.result.as_ref().expect("prep 1 ref").id.clone();
    b.confirm_transfer_to_studio(&handoff_id).await;

    let resumed = b
        .client
        .resume_tree(v1::ResumeTreeRequest {
            meta: common::meta(mission_target(), rev),
        })
        .await
        .expect("resume");
    assert_eq!(phase(&resumed), v1::ReceiptPhase::Completed);
    rev = resumed.result.as_ref().expect("resume ref").revision;
    assert!(b.mission_checkpoint(MISSION_LIVE).is_none());

    let pause2 = b
        .client
        .pause_tree(v1::PauseTreeRequest {
            meta: common::meta(mission_target(), rev),
        })
        .await
        .expect("pause 2");
    assert_eq!(phase(&pause2), v1::ReceiptPhase::Completed);
    let ckpt2 = b.mission_checkpoint(MISSION_LIVE).expect("checkpoint 2");

    let prep2 = b
        .client
        .prepare_transfer(v1::PrepareTransferRequest {
            meta: common::meta(prepare_target(), 1),
            transfer_ref: Some(ckpt2.clone()),
        })
        .await
        .expect("prepare 2");
    let unacked = b
        .client
        .handoff_mission(v1::HandoffMissionRequest {
            meta: common::meta(mission_target(), 0),
            destination_id: ENV_STUDIO.into(),
            checkpoint_ref: Some(ckpt2.clone()),
            handoff_fence: 2,
        })
        .await
        .expect("unacked handoff");
    b.confirm_transfer_to_studio(&handoff_id).await;

    let handed = b
        .client
        .handoff_mission(v1::HandoffMissionRequest {
            meta: common::meta(mission_target(), 0),
            destination_id: ENV_STUDIO.into(),
            checkpoint_ref: Some(ckpt2),
            handoff_fence: 2,
        })
        .await
        .expect("committed handoff");

    let out = HandoffReceipts {
        first_prepare: (phase(&prep1), prep1.revision, prep1.result),
        second_prepare: (phase(&prep2), prep2.revision, prep2.result),
        unacked_after_reprepare: (
            phase(&unacked),
            issue_code(&unacked),
            unacked.issue.and_then(|i| i.blockers),
        ),
        committed_handoff: (phase(&handed), handed.revision, handed.result),
    };
    b.close();
    out
}

#[tokio::test]
async fn handoff_prepare_and_commit_receipt_revisions_match() {
    let seen = parity(handoff_prepare_and_commit_receipt_revisions).await;
    let handoff_id = format!("handoff-{MISSION_LIVE}-2");
    let handoff_ref = |revision: u64| {
        Some(v1::Ref {
            kind: "handoffs".into(),
            id: handoff_id.clone(),
            revision,
            environment_id: ENV_LOCAL.into(),
        })
    };
    assert_eq!(
        seen.first_prepare,
        (v1::ReceiptPhase::Accepted, 1, handoff_ref(1))
    );
    assert_eq!(
        seen.second_prepare,
        (v1::ReceiptPhase::Accepted, 2, handoff_ref(2))
    );
    assert_eq!(
        seen.unacked_after_reprepare,
        (
            v1::ReceiptPhase::Rejected,
            Some(v1::IssueCode::GateBlocked),
            Some(v1::Ref {
                kind: "transfer_acknowledgment".into(),
                id: handoff_id.clone(),
                revision: 2,
                environment_id: ENV_LOCAL.into(),
            })
        )
    );
    assert_eq!(
        seen.committed_handoff,
        (v1::ReceiptPhase::Accepted, 3, handoff_ref(3))
    );
}

#[derive(Debug, PartialEq)]
struct TranscriptRow {
    id: String,
    thread_id: String,
    turn_id: String,
    wave_id: String,
    ordinal: u64,
    occurred_at: Option<prost_types::Timestamp>,
    body: Option<v1::transcript_item::Body>,
}

async fn map_view_transcript(b: Backend) -> Vec<TranscriptRow> {
    let page = b
        .client
        .list_transcript(v1::ListTranscriptRequest {
            window: Some(v1::Window {
                target: Some(v1::Target {
                    environment_id: ENV_LOCAL.into(),
                    thread_id: Some(THREAD_MAP_VIEW.into()),
                    ..Default::default()
                }),
                page: Some(v1::PageRequest {
                    page_size: 50,
                    page_token: String::new(),
                }),
                ..Default::default()
            }),
        })
        .await
        .expect("list map view transcript");
    let rows = page
        .rows
        .into_iter()
        .map(|item| TranscriptRow {
            id: rid(&item.r#ref),
            thread_id: item.thread_id,
            turn_id: item.turn_id,
            wave_id: item.wave_id,
            ordinal: item.ordinal,
            occurred_at: item.occurred_at,
            body: item.body,
        })
        .collect();
    b.close();
    rows
}

#[tokio::test]
async fn map_view_transcript_matches_across_shadow_and_grpc() {
    let rows = parity(map_view_transcript).await;
    assert_eq!(rows.len(), 7);
    let ordinals: Vec<u64> = rows.iter().map(|r| r.ordinal).collect();
    assert_eq!(ordinals, vec![1, 2, 3, 4, 5, 6, 7]);
    assert!(rows.iter().all(|r| r.thread_id == THREAD_MAP_VIEW));
    assert!(rows.iter().all(|r| r.wave_id == WAVE_03));
    assert_eq!(
        rows.last().map(|r| r.turn_id.as_str()),
        Some("turn-map-view-01")
    );
    let text_count = rows
        .iter()
        .filter(|r| matches!(r.body, Some(v1::transcript_item::Body::Text(_))))
        .count();
    let tool_count = rows
        .iter()
        .filter(|r| matches!(r.body, Some(v1::transcript_item::Body::Tool(_))))
        .count();
    assert_eq!(text_count, 4);
    assert_eq!(tool_count, 3);
}
