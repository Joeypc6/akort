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
