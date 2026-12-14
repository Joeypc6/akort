use akort_client::v1::client_frame::Frame as Out;
use akort_client::v1::server_frame::Frame as In;
use akort_client::{Collection, InterestPhase, InterestSpec, InterestTable, SyncAction, v1};

const ENV: &str = "env-local";

fn spec(id: &str) -> InterestSpec {
    InterestSpec {
        interest_id: id.to_owned(),
        collection: Collection::All,
        target: v1::Target::default(),
        filter: String::new(),
        page_size: 0,
    }
}

fn ready(id: &str, generation: u64, cut: u64) -> v1::ServerFrame {
    v1::ServerFrame {
        frame: Some(In::Ready(v1::SubscribeReady {
            interest_id: id.into(),
            generation,
            snapshot_cursor: cut,
        })),
    }
}

fn delta(id: &str, generation: u64, cursor: u64) -> v1::ServerFrame {
    v1::ServerFrame {
        frame: Some(In::Delta(v1::DeltaFrame {
            cursor,
            interest_id: id.into(),
            generation,
            event: Some(v1::Event {
                event_id: format!("evt-{cursor}"),
                client_request_id: None,
                change: None,
            }),
        })),
    }
}

fn caught_up(id: &str, generation: u64, cursor: u64) -> v1::ServerFrame {
    v1::ServerFrame {
        frame: Some(In::CaughtUp(v1::CaughtUpFrame {
            interest_id: id.into(),
            generation,
            cursor,
        })),
    }
}

fn gap(id: &str, generation: u64, from: u64, to: u64) -> v1::ServerFrame {
    v1::ServerFrame {
        frame: Some(In::Gap(v1::GapFrame {
            interest_id: id.into(),
            generation,
            from_cursor: from,
            to_cursor: to,
            reason: "expired".into(),
        })),
    }
}

fn subscribe(frame: &v1::ClientFrame) -> &v1::SubscribeRequest {
    match &frame.frame {
        Some(Out::Subscribe(s)) => s,
        other => panic!("expected subscribe, got {other:?}"),
    }
}

fn ack(frame: Option<v1::ClientFrame>) -> v1::AckFrame {
    match frame.and_then(|f| f.frame) {
        Some(Out::Ack(a)) => a,
        other => panic!("expected ack, got {other:?}"),
    }
}

/// Applies every `Apply` action and returns the acknowledgments the store would send.
fn apply(table: &mut InterestTable, actions: Vec<SyncAction>) -> Vec<v1::AckFrame> {
    actions
        .into_iter()
        .filter_map(|action| match action {
            SyncAction::Apply {
                interest_id,
                generation,
                cursor,
                ..
            } => table.committed(&interest_id, generation, cursor),
            _ => None,
        })
        .map(|f| ack(Some(f)))
        .collect()
}

fn phase(table: &InterestTable, id: &str) -> InterestPhase {
    table
        .statuses()
        .into_iter()
        .find(|s| s.interest_id == id)
        .unwrap()
        .phase
}

#[test]
fn overlapping_interests_survive_delayed_snapshot_reconnect_and_retired_frames() {
    let mut t = InterestTable::new(ENV);
    let a1 = t.subscribe(spec("A"));
    let b1 = t.subscribe(spec("B"));
    assert_eq!(
        (subscribe(&a1).generation, subscribe(&b1).generation),
        (1, 1)
    );
    assert_eq!(subscribe(&a1).after_cursor, None);

    assert!(matches!(
        t.on_frame(ready("A", 1, 10)).as_slice(),
        [SyncAction::LoadSnapshot { cut: 10, .. }]
    ));
    assert!(matches!(
        t.on_frame(ready("B", 1, 10)).as_slice(),
        [SyncAction::LoadSnapshot { cut: 10, .. }]
    ));

    let installed = t.snapshot_installed("A", 1).unwrap();
    assert_eq!(
        apply(&mut t, vec![installed])
            .iter()
            .map(|a| a.cursor)
            .collect::<Vec<_>>(),
        [10]
    );

    let shared_a = t.on_frame(delta("A", 1, 11));
    assert_eq!(
        apply(&mut t, shared_a)[0].cursor,
        11,
        "A applies and acknowledges while B loads"
    );
    assert!(
        t.on_frame(delta("B", 1, 11)).is_empty(),
        "B buffers without acknowledging"
    );
    assert!(
        t.committed("B", 1, 11).is_none(),
        "never acknowledge a loading interest"
    );
    assert_eq!(phase(&t, "B"), InterestPhase::Loading);

    let frames = t.reconnect();
    let a2 = frames
        .iter()
        .map(subscribe)
        .find(|s| s.interest_id == "A")
        .unwrap()
        .clone();
    let b2 = frames
        .iter()
        .map(subscribe)
        .find(|s| s.interest_id == "B")
        .unwrap()
        .clone();
    assert_eq!(
        (a2.generation, a2.after_cursor),
        (2, Some(11)),
        "A resumes from its own cursor"
    );
    assert_eq!(
        (b2.generation, b2.after_cursor),
        (2, None),
        "B restarts at a fresh cut"
    );

    let dropped = t.dropped_retired();
    assert!(
        t.snapshot_installed("B", 1).is_none(),
        "retired snapshot is discarded"
    );
    assert!(t.on_frame(delta("B", 1, 12)).is_empty());
    assert!(t.on_frame(ready("B", 1, 12)).is_empty());
    assert!(
        t.committed("A", 1, 12).is_none(),
        "retired acknowledgment dropped"
    );
    assert!(t.dropped_retired() >= dropped + 3);

    assert!(
        t.on_frame(ready("A", 2, 11)).is_empty(),
        "echoed cut needs no snapshot"
    );
    assert_eq!(phase(&t, "A"), InterestPhase::Live);
    let a_next = t.on_frame(delta("A", 2, 12));
    assert_eq!(
        apply(&mut t, a_next)[0].cursor,
        12,
        "A keeps advancing before B is released"
    );

    assert!(matches!(
        t.on_frame(ready("B", 2, 12)).as_slice(),
        [SyncAction::LoadSnapshot {
            cut: 12,
            generation: 2,
            ..
        }]
    ));
    assert!(t.on_frame(delta("B", 2, 12)).is_empty());
    assert!(t.on_frame(delta("B", 2, 13)).is_empty());
    assert!(t.on_frame(delta("B", 2, 13)).is_empty());
    assert!(t.on_frame(caught_up("B", 2, 14)).is_empty());
    let drained = t.snapshot_installed("B", 2).unwrap();
    let SyncAction::Apply { cursor, events, .. } = &drained else {
        panic!("apply")
    };
    assert_eq!(
        (*cursor, events.len()),
        (14, 1),
        "only new-generation deltas after the cut, deduplicated"
    );
    assert_eq!(
        apply(&mut t, vec![drained])[0],
        v1::AckFrame {
            cursor: 14,
            interest_id: "B".into(),
            generation: 2
        }
    );
}

#[test]
fn live_deltas_dedupe_and_caught_up_certifies_progress() {
    let mut t = InterestTable::new(ENV);
    t.subscribe(spec("A"));
    t.on_frame(ready("A", 1, 5));
    let installed = t.snapshot_installed("A", 1).unwrap();
    apply(&mut t, vec![installed]);
    let first = t.on_frame(delta("A", 1, 9));
    assert_eq!(apply(&mut t, first).len(), 1);
    assert!(t.on_frame(delta("A", 1, 9)).is_empty(), "duplicate cursor");
    assert!(t.on_frame(delta("A", 1, 7)).is_empty(), "older cursor");
    let certify = t.on_frame(caught_up("A", 1, 20));
    assert_eq!(
        apply(&mut t, certify)[0].cursor,
        20,
        "sparse filtered positions are valid"
    );
    assert!(t.on_frame(caught_up("A", 1, 20)).is_empty());
    let metrics = v1::ServerFrame {
        frame: Some(In::Metrics(v1::MetricBatch::default())),
    };
    assert!(
        t.on_frame(metrics).is_empty(),
        "metrics never certify progress"
    );
}

#[test]
fn gap_rebases_only_that_interest() {
    let mut t = InterestTable::new(ENV);
    t.subscribe(spec("A"));
    t.subscribe(spec("B"));
    for id in ["A", "B"] {
        t.on_frame(ready(id, 1, 3));
        let installed = t.snapshot_installed(id, 1).unwrap();
        apply(&mut t, vec![installed]);
    }
    let actions = t.on_frame(gap("A", 1, 3, 40));
    let [SyncAction::Send(frame)] = actions.as_slice() else {
        panic!("resubscribe")
    };
    let s = subscribe(frame);
    assert_eq!(
        (s.interest_id.as_str(), s.generation, s.after_cursor),
        ("A", 2, None)
    );
    assert!(t.on_frame(delta("A", 1, 41)).is_empty());
    let b = t.on_frame(delta("B", 1, 41));
    assert_eq!(apply(&mut t, b)[0].cursor, 41, "B is unaffected");
}

#[test]
fn buffer_overflow_rebases_and_epoch_change_forces_fresh_cuts() {
    let mut t = InterestTable::new(ENV).with_buffer_budget(64);
    t.subscribe(spec("A"));
    t.on_frame(ready("A", 1, 1));
    let mut rebased = false;
    for cursor in 2..20 {
        if let [SyncAction::Send(frame)] = t.on_frame(delta("A", 1, cursor)).as_slice() {
            assert_eq!(subscribe(frame).generation, 2);
            rebased = true;
            break;
        }
    }
    assert!(rebased, "per-interest byte budget enforced");

    let mut t = InterestTable::new(ENV);
    t.observe_epoch("epoch-1");
    t.subscribe(spec("A"));
    t.on_frame(ready("A", 1, 4));
    let installed = t.snapshot_installed("A", 1).unwrap();
    apply(&mut t, vec![installed]);
    let resume = t.reconnect();
    assert_eq!(
        subscribe(&resume[0]).stream_epoch.as_deref(),
        Some("epoch-1")
    );
    t.on_frame(ready("A", 2, 4));
    t.observe_epoch("epoch-2");
    let fresh = t.reconnect();
    assert_eq!(
        subscribe(&fresh[0]).after_cursor,
        None,
        "replaced history restarts at a fresh cut"
    );
}

#[test]
fn close_retires_the_interest() {
    let mut t = InterestTable::new(ENV);
    t.subscribe(spec("A"));
    let close = t.close("A").unwrap();
    assert!(matches!(
        close.frame,
        Some(Out::Close(v1::Close { generation: 1, .. }))
    ));
    assert!(t.on_frame(ready("A", 1, 1)).is_empty());
    assert!(t.statuses().is_empty());
}

fn r(kind: &str, id: &str, revision: u64) -> Option<v1::Ref> {
    Some(v1::Ref {
        kind: kind.to_owned(),
        id: id.to_owned(),
        revision,
        environment_id: ENV.to_owned(),
    })
}

fn route(harness: &str, model: &str, pool: &str) -> v1::RouteTarget {
    v1::RouteTarget {
        environment_id: ENV.to_owned(),
        harness_key: harness.to_owned(),
        model_key: model.to_owned(),
        pool_key: pool.to_owned(),
        effort_key: None,
        execution_mode: None,
    }
}

#[test]
fn deleted_handles_both_singular_and_plural_kinds() {
    use akort_client::StoreSnapshot;
    use akort_client::v1::event::Change;

    let mut snap = StoreSnapshot::default();
    snap.apply_change(Change::Agent(v1::Agent {
        r#ref: r("agent", "a1", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::Agent(v1::Agent {
        r#ref: r("agents", "a2", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::Mission(v1::Mission {
        r#ref: r("mission", "m1", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::Mission(v1::Mission {
        r#ref: r("missions", "m2", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::QueueItem(v1::QueueItem {
        r#ref: r("queue_item", "q1", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::QueueItem(v1::QueueItem {
        r#ref: r("queue", "q2", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::Edge(v1::Edge {
        r#ref: r("edge", "e1", 1),
        prerequisite_id: "n1".into(),
        dependent_id: "n2".into(),
        required_output: String::new(),
    }));
    snap.apply_change(Change::Edge(v1::Edge {
        r#ref: r("edges", "e2", 1),
        prerequisite_id: "n2".into(),
        dependent_id: "n3".into(),
        required_output: String::new(),
    }));
    snap.apply_change(Change::QuotaWindow(v1::QuotaWindow {
        r#ref: r("quota_window", "qw1", 1),
        account_key: "acct-1".into(),
        window_key: "5h".into(),
        ..Default::default()
    }));
    snap.apply_change(Change::QuotaWindow(v1::QuotaWindow {
        r#ref: r("quotas", "qw2", 1),
        account_key: "acct-1".into(),
        window_key: "7d".into(),
        ..Default::default()
    }));
    snap.apply_change(Change::ConnectionRoute(v1::ConnectionRoute {
        r#ref: r("connection_route", "cr1", 1),
        environment_id: ENV.into(),
        ..Default::default()
    }));
    snap.apply_change(Change::ConnectionRoute(v1::ConnectionRoute {
        r#ref: r("routes", "cr2", 1),
        environment_id: ENV.into(),
        ..Default::default()
    }));
    snap.apply_change(Change::PullRequest(v1::PullRequest {
        r#ref: r("pull_request", "pr1", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::PullRequest(v1::PullRequest {
        r#ref: r("prs", "pr2", 1),
        ..Default::default()
    }));
    snap.apply_change(Change::Pin(v1::Pin {
        r#ref: r("pin", "pin-a1", 2),
        agent_id: "a1".into(),
        generation: 2,
        ..Default::default()
    }));
    snap.apply_change(Change::Pin(v1::Pin {
        r#ref: r("pins", "a2", 3),
        agent_id: "a2".into(),
        generation: 3,
        ..Default::default()
    }));

    for del in [
        r("agent", "a1", 0),
        r("agents", "a2", 0),
        r("mission", "m1", 0),
        r("missions", "m2", 0),
        r("queue_item", "q1", 0),
        r("queue", "q2", 0),
        r("edge", "e1", 0),
        r("edges", "e2", 0),
        r("quota_window", "qw1", 0),
        r("quotas", "qw2", 0),
        r("connection_route", "cr1", 0),
        r("routes", "cr2", 0),
        r("pull_request", "pr1", 0),
        r("prs", "pr2", 0),
    ] {
        snap.apply_change(Change::Deleted(del.unwrap()));
    }
    assert!(snap.agents.is_empty());
    assert!(snap.missions.is_empty());
    assert!(snap.queue.is_empty());
    assert!(snap.plan_edges.is_empty());
    assert!(snap.quotas.is_empty());
    assert!(snap.connection_routes.is_empty());
    assert!(snap.prs.is_empty());

    snap.apply_change(Change::Deleted(r("pin", "pin-a1", 2).unwrap()));
    assert!(snap.pins.contains_key("a1"), "stale pin delete ignored");
    snap.apply_change(Change::Deleted(r("pin", "pin-a1", 3).unwrap()));
    assert!(!snap.pins.contains_key("a1"));
    snap.apply_change(Change::Deleted(r("pins", "a2", 0).unwrap()));
    assert!(!snap.pins.contains_key("a2"));
}

#[test]
fn queue_view_preserves_text_preview_and_applies_optimistic_edits() {
    use akort_client::{PendingCommand, PendingPhase, PendingPreview, StoreSnapshot};
    use std::sync::Arc;

    let mut snap = StoreSnapshot::default();
    let q = Arc::make_mut(&mut snap.queue);
    q.insert(
        "q1".into(),
        v1::QueueItem {
            r#ref: r("queue_item", "q1", 1),
            thread_id: "t1".into(),
            order_key: "001".into(),
            text_preview: "first prompt".into(),
            ..Default::default()
        },
    );
    q.insert(
        "q2".into(),
        v1::QueueItem {
            r#ref: r("queue_item", "q2", 1),
            thread_id: "t1".into(),
            order_key: "002".into(),
            text_preview: "second prompt".into(),
            ..Default::default()
        },
    );
    q.insert(
        "q3".into(),
        v1::QueueItem {
            r#ref: r("queue_item", "q3", 1),
            thread_id: "t1".into(),
            order_key: "003".into(),
            text_preview: String::new(),
            ..Default::default()
        },
    );

    let baseline = snap.queue_view("t1");
    assert_eq!(baseline.len(), 3);
    assert_eq!(baseline[0].text.as_deref(), Some("first prompt"));
    assert_eq!(baseline[1].text.as_deref(), Some("second prompt"));
    assert_eq!(baseline[2].text, None);

    let pending = Arc::make_mut(&mut snap.pending);
    pending.insert(
        "req-1".into(),
        PendingCommand {
            client_request_id: "req-1".into(),
            method: "edit_queue",
            target: None,
            phase: PendingPhase::Sending,
            preview: PendingPreview::QueueEdit {
                item_id: "q2".into(),
                held: None,
                removed: false,
                text: Some("edited second".into()),
                before_id: None,
            },
        },
    );
    pending.insert(
        "req-2".into(),
        PendingCommand {
            client_request_id: "req-2".into(),
            method: "edit_queue",
            target: None,
            phase: PendingPhase::Sending,
            preview: PendingPreview::QueueEdit {
                item_id: "q3".into(),
                held: None,
                removed: false,
                text: None,
                before_id: Some(Some("q1".into())),
            },
        },
    );
    pending.insert(
        "req-3".into(),
        PendingCommand {
            client_request_id: "req-3".into(),
            method: "edit_queue",
            target: None,
            phase: PendingPhase::Sending,
            preview: PendingPreview::QueueEdit {
                item_id: "q1".into(),
                held: None,
                removed: false,
                text: None,
                before_id: Some(None),
            },
        },
    );

    let optimistic = snap.queue_view("t1");
    let ids: Vec<&str> = optimistic.iter().map(|e| e.item_id.as_str()).collect();
    assert_eq!(ids, vec!["q3", "q2", "q1"]);
    assert_eq!(optimistic[1].text.as_deref(), Some("edited second"));
}

#[test]
fn thread_transcript_sorts_and_latest_handoff_selects_newest() {
    use akort_client::StoreSnapshot;
    use akort_client::v1::transcript_item::Body;
    use std::sync::Arc;

    let mut snap = StoreSnapshot::default();
    let t = Arc::make_mut(&mut snap.transcript);
    t.insert(
        "ti-2".into(),
        v1::TranscriptItem {
            r#ref: r("transcript_item", "ti-2", 1),
            thread_id: "t1".into(),
            ordinal: 2,
            body: Some(Body::Handoff(v1::HandoffNotice {
                from_account_key: "acct-a".into(),
                to_account_key: "acct-b".into(),
                pin_generation: 2,
                ..Default::default()
            })),
            ..Default::default()
        },
    );
    t.insert(
        "ti-1".into(),
        v1::TranscriptItem {
            r#ref: r("transcript_item", "ti-1", 1),
            thread_id: "t1".into(),
            ordinal: 1,
            body: Some(Body::Text(v1::TextSegment {
                text: "hello".into(),
                ..Default::default()
            })),
            ..Default::default()
        },
    );
    t.insert(
        "ti-3".into(),
        v1::TranscriptItem {
            r#ref: r("transcript_item", "ti-3", 1),
            thread_id: "t1".into(),
            ordinal: 5,
            body: Some(Body::Handoff(v1::HandoffNotice {
                from_account_key: "acct-b".into(),
                to_account_key: "acct-c".into(),
                pin_generation: 3,
                ..Default::default()
            })),
            ..Default::default()
        },
    );
    t.insert(
        "ti-other".into(),
        v1::TranscriptItem {
            r#ref: r("transcript_item", "ti-other", 1),
            thread_id: "t2".into(),
            ordinal: 9,
            body: Some(Body::Handoff(v1::HandoffNotice {
                pin_generation: 99,
                ..Default::default()
            })),
            ..Default::default()
        },
    );

    let items = snap.thread_transcript("t1");
    let ordinals: Vec<u64> = items.iter().map(|i| i.ordinal).collect();
    assert_eq!(ordinals, vec![1, 2, 5]);
    let handoff = snap.latest_handoff("t1").expect("handoff");
    assert_eq!(handoff.pin_generation, 3);
    assert_eq!(handoff.to_account_key, "acct-c");
    assert!(snap.latest_handoff("missing").is_none());
}

#[test]
fn agent_route_state_and_needs_you_source_and_env_routes() {
    use akort_client::StoreSnapshot;
    use akort_client::v1::fallback_policy::Scope;
    use std::sync::Arc;

    let mut snap = StoreSnapshot::default();
    Arc::make_mut(&mut snap.missions).insert(
        "m1".into(),
        v1::Mission {
            r#ref: r("mission", "m1", 1),
            root_id: "root-1".into(),
            title: "Ship Wave 2".into(),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.agents).insert(
        "root-1".into(),
        v1::Agent {
            r#ref: r("agent", "root-1", 1),
            thread_id: "th-root".into(),
            title: "Coordinator".into(),
            role_key: "coordinator".into(),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.agents).insert(
        "child-1".into(),
        v1::Agent {
            r#ref: r("agent", "child-1", 1),
            parent_id: Some("root-1".into()),
            thread_id: "th-child".into(),
            title: "Lane A1".into(),
            role_key: "worker".into(),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.accounts).insert(
        "acct-backup".into(),
        v1::Account {
            r#ref: r("account", "acct-backup", 1),
            label: "Backup".into(),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.quotas).insert(
        "q-5h".into(),
        v1::QuotaWindow {
            r#ref: r("quota_window", "q-5h", 1),
            account_key: "acct-backup".into(),
            window_key: "5h".into(),
            used_fraction: 0.25,
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.policies).insert(
        "pol-role".into(),
        v1::FallbackPolicy {
            r#ref: r("policy", "pol-role", 1),
            scope: Some(Scope::RoleKey("worker".into())),
            primary: Some(route("claude", "sonnet", "pool-a")),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.policies).insert(
        "pol-mission".into(),
        v1::FallbackPolicy {
            r#ref: r("policy", "pol-mission", 1),
            scope: Some(Scope::MissionId("m1".into())),
            primary: Some(route("codex", "gpt-5", "pool-primary")),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.pins).insert(
        "child-1".into(),
        v1::Pin {
            r#ref: r("pin", "pin-child-1", 2),
            agent_id: "child-1".into(),
            route: Some(route("claude", "sonnet", "pool-backup")),
            account_key: "acct-backup".into(),
            generation: 2,
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.route_events).insert(
        "re-1".into(),
        v1::RouteEvent {
            r#ref: r("route_event", "re-1", 1),
            agent_id: "child-1".into(),
            pin_generation: 2,
            kind: Some(v1::RouteEventKind::Rollover as i32),
            ..Default::default()
        },
    );

    let rs = snap.agent_route_state("child-1");
    assert_eq!(rs.pin.unwrap().generation, 2);
    assert_eq!(rs.account.unwrap().label, "Backup");
    assert_eq!(rs.quotas.len(), 1);
    assert_eq!(
        rs.effective_policy.unwrap().r#ref.as_ref().unwrap().id,
        "pol-mission",
        "mission policy takes precedence over role policy"
    );
    assert!(rs.can_failback);

    let req_fallback = v1::OwnerRequest {
        r#ref: r("owner_request", "or-1", 1),
        source_id: "child-1".into(),
        ..Default::default()
    };
    let src = snap.needs_you_source(&req_fallback);
    assert_eq!(src.mission_id, Some("m1"));
    assert_eq!(src.mission_title, Some("Ship Wave 2"));
    assert_eq!(src.agent_title, Some("Lane A1"));
    assert_eq!(src.agent_role, Some("worker"));

    let req_wire = v1::OwnerRequest {
        r#ref: r("owner_request", "or-2", 1),
        source_id: "child-1".into(),
        source_mission_id: Some("wire-m".into()),
        source_mission_title: Some("Wire Mission".into()),
        source_agent_title: Some("Wire Agent".into()),
        source_agent_role: Some("reviewer".into()),
        ..Default::default()
    };
    let wire_src = snap.needs_you_source(&req_wire);
    assert_eq!(wire_src.mission_id, Some("wire-m"));
    assert_eq!(wire_src.mission_title, Some("Wire Mission"));
    assert_eq!(wire_src.agent_title, Some("Wire Agent"));
    assert_eq!(wire_src.agent_role, Some("reviewer"));

    Arc::make_mut(&mut snap.connection_routes).insert(
        "r-lan".into(),
        v1::ConnectionRoute {
            r#ref: r("connection_route", "r-lan", 1),
            environment_id: ENV.into(),
            preferred: false,
            address: "10.0.0.2:7000".into(),
            ..Default::default()
        },
    );
    Arc::make_mut(&mut snap.connection_routes).insert(
        "r-ts".into(),
        v1::ConnectionRoute {
            r#ref: r("connection_route", "r-ts", 1),
            environment_id: ENV.into(),
            preferred: true,
            address: "100.64.0.2:7000".into(),
            ..Default::default()
        },
    );
    assert_eq!(snap.environment_routes(ENV).len(), 2);
    assert_eq!(
        snap.preferred_route(ENV).unwrap().address,
        "100.64.0.2:7000"
    );
}
