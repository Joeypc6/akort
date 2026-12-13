mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use akort_client::shadow::atlas::*;
use akort_client::{
    AkortStore, BackendMode, Collection, ConnectionState, InterestPhase, InterestSpec,
    MemoryDeviceStorage, QueueEdit, ScenarioInput, StoreSnapshot, connect, v1,
};
use common::*;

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

async fn started() -> (
    Arc<dyn akort_client::AkortClient>,
    akort_client::ShadowControls,
    AkortStore,
) {
    let connected = connect(BackendMode::Shadow).await.unwrap();
    let controls = connected.shadow.clone().expect("shadow controls");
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
    (connected.client, controls, store)
}

/// Every acknowledgment is strictly increasing per `(interest_id, generation)`.
fn assert_ack_order(acks: &[v1::AckFrame]) {
    let mut last: BTreeMap<(String, u64), u64> = BTreeMap::new();
    for ack in acks {
        let key = (ack.interest_id.clone(), ack.generation);
        if let Some(prev) = last.get(&key) {
            assert!(ack.cursor > *prev, "ack regressed: {ack:?}");
        }
        last.insert(key, ack.cursor);
    }
}

#[tokio::test]
async fn store_projects_the_atlas_snapshot_and_live_deltas() {
    let (_client, controls, store) = started().await;
    let s = store.snapshot();
    assert_eq!(s.connection, ConnectionState::Live);
    assert_eq!(s.missions.len(), 4);
    assert_eq!(s.agents.len() as u64, LIVE_COURIER_AGENT_COUNT);
    let counts = s.missions[MISSION_LIVE].counts.unwrap();
    assert_eq!((counts.running, counts.waiting), (18, 6));
    let open = s.open_requests();
    assert_eq!(open.len(), 2);
    assert!(open[0].blocking);
    assert_eq!(s.queue_view(THREAD_COORDINATOR).len(), 2);
    assert_eq!(s.untriaged(NODE_MAP_VIEW).len(), 2);
    assert_eq!(s.prs.len(), 4);
    assert_eq!(s.pins_on(ACCOUNT_NORTH), 8);
    assert!(s.recovery_banner().is_none());

    store.set_draft(THREAD_COORDINATOR, COORDINATOR_DRAFT);
    let receipt = store
        .queue_message(THREAD_COORDINATOR, "Re-run the replay suite")
        .await
        .unwrap();
    assert_eq!(phase(&receipt), v1::ReceiptPhase::Completed);
    let s = until(&store, |s| {
        s.queue_view(THREAD_COORDINATOR)
            .iter()
            .filter(|q| !q.tentative)
            .count()
            == 3
            && s.pending.is_empty()
    })
    .await;
    assert_eq!(
        s.drafts[THREAD_COORDINATOR], COORDINATOR_DRAFT,
        "draft stays distinct from the queue"
    );

    let before = store.snapshot().revision;
    inject(
        &controls,
        ScenarioInput::CompleteChild {
            agent_id: AGENT_EVENTS.into(),
        },
    )
    .await;
    let s = until(&store, |s| {
        s.agents[AGENT_EVENTS].state == Some(v1::AgentState::Done as i32)
    })
    .await;
    assert!(s.revision > before);
    assert_eq!(s.waves[WAVE_03].finished_count, 5);

    let acks = controls.acks();
    assert!(!acks.is_empty());
    assert_ack_order(&acks);
    let applied = |id: &str| s.interest(id).unwrap().applied_cursor.unwrap();
    for ack in &acks {
        assert!(
            ack.cursor <= applied(&ack.interest_id),
            "ack never precedes application"
        );
    }
    store.close();
}

#[tokio::test]
async fn tentative_queue_edits_resolve_through_the_reducer() {
    let (_client, _controls, store) = started().await;
    let held = store
        .edit_queue("queue-001", QueueEdit::SetHeld(true))
        .await
        .unwrap();
    assert_eq!(phase(&held), v1::ReceiptPhase::Completed);
    let s = until(&store, |s| {
        s.queue.get("queue-001").is_some_and(|q| q.held) && s.pending.is_empty()
    })
    .await;
    assert!(s.queue_view(THREAD_COORDINATOR)[0].held);
    let removed = store
        .edit_queue("queue-002", QueueEdit::Remove)
        .await
        .unwrap();
    assert_eq!(phase(&removed), v1::ReceiptPhase::Completed);
    until(&store, |s| !s.queue.contains_key("queue-002")).await;
    let s = until(&store, |s| s.pending.is_empty()).await;
    assert_eq!(s.queue_view(THREAD_COORDINATOR).len(), 1);
    store.close();
}

#[tokio::test]
async fn lost_queue_reply_reconciles_to_exactly_one_item() {
    let (client, controls, store) = started().await;
    let storage = MemoryDeviceStorage::new();
    let detached = AkortStore::with_storage(client.clone(), scope(), Arc::new(storage.clone()));
    let staged = detached
        .stage(
            v1::StagePurpose::MessageBody,
            b"Check the offline banner".to_vec(),
        )
        .await
        .unwrap();
    inject(&controls, ScenarioInput::LoseNextReply).await;
    let request = v1::QueueRequest {
        meta: meta(
            v1::Target {
                thread_id: Some(THREAD_COORDINATOR.into()),
                ..target()
            },
            0,
        ),
        message_ref: Some(staged),
    };
    let receipt = detached
        .submit(akort_client::Command::Queue(request))
        .await
        .unwrap();
    assert_eq!(
        phase(&receipt),
        v1::ReceiptPhase::Completed,
        "reconciled by GetReceipt"
    );
    assert_eq!(
        controls.dispatch_count("queue"),
        1,
        "one dispatch, no resend"
    );
    assert!(
        storage.state(&scope()).intents.is_empty(),
        "outbox cleared after settlement"
    );
    until(&store, |s| s.queue_view(THREAD_COORDINATOR).len() == 3).await;
    store.close();
}

#[tokio::test]
async fn reconnect_resumes_each_interest_in_a_fresh_generation() {
    let (_client, controls, store) = started().await;
    let before = store
        .snapshot()
        .interest("queue-coordinator")
        .unwrap()
        .generation;
    inject(&controls, ScenarioInput::DisconnectClients).await;
    inject(
        &controls,
        ScenarioInput::CompleteChild {
            agent_id: AGENT_EVENTS.into(),
        },
    )
    .await;
    let after = until(&store, move |s| {
        live(s, "environment")
            && s.interest("queue-coordinator")
                .is_some_and(|i| i.generation > before)
            && s.agents[AGENT_EVENTS].state == Some(v1::AgentState::Done as i32)
    })
    .await;
    assert_eq!(after.connection, ConnectionState::Live);
    assert_eq!(
        after.waves[WAVE_03].finished_count, 5,
        "missed delta replayed once"
    );
    let acks = controls.acks();
    assert_ack_order(&acks);
    store
        .queue_message(THREAD_COORDINATOR, "after reconnect")
        .await
        .unwrap();
    until(&store, |s| {
        s.queue_view(THREAD_COORDINATOR)
            .iter()
            .filter(|q| !q.tentative)
            .count()
            == 3
    })
    .await;

    store.reconnect_now();
    until(&store, |s| {
        live(s, "tree-live") && s.interest("tree-live").unwrap().generation >= 3
    })
    .await;
    assert!(controls.session_count() >= 1);
    store.close();
}

#[tokio::test]
async fn zero_count_batch_wins_over_a_delayed_attempt_page() {
    let (client, controls, store) = started().await;
    let leads = vec![AGENT_CLIENT.to_owned(), AGENT_QUALITY.to_owned()];
    inject(
        &controls,
        ScenarioInput::LinkUp {
            recovery_paused: leads.clone(),
        },
    )
    .await;
    let s = until(&store, |s| s.recovery_banner().is_some()).await;
    let banner = s.recovery_banner().unwrap();
    assert_eq!((banner.unresolved_count, banner.total_leads), (2, 2));

    let delayed = client
        .resume_all(v1::ResumeAllRequest {
            recovery_id: banner.recovery_id.clone(),
            lead_ids: vec![AGENT_CLIENT.into()],
            idempotency_key: akort_proto::new_request_id(),
        })
        .await
        .unwrap();
    assert_eq!(delayed.remaining_unresolved, 1);

    let response = store
        .resume_all(&banner.recovery_id, vec![AGENT_QUALITY.into()])
        .await
        .unwrap();
    assert_eq!(response.remaining_unresolved, 0);
    let rid = banner.recovery_id.clone();
    until(&store, move |s| {
        s.recovery_batches
            .get(&rid)
            .is_some_and(|b| b.unresolved_count == 0)
    })
    .await;
    assert!(store.snapshot().recovery_banner().is_none());

    store.merge_resume_outcomes(&delayed);
    let s = store.snapshot();
    assert!(
        s.recovery_banner().is_none(),
        "attempt snapshot never reopens a cleared batch"
    );
    assert_eq!(s.recovery_batches[&banner.recovery_id].unresolved_count, 0);
    let outcome = &s.recovery_outcomes[&(banner.recovery_id.clone(), AGENT_CLIENT.to_owned())];
    assert_eq!(
        outcome.status,
        Some(v1::RecoveryOutcomeStatus::RecoveryOutcomeResumed as i32)
    );
    store.close();
}

#[tokio::test]
async fn resume_all_pages_all_four_outcomes_and_retries_only_unresolved() {
    let (client, controls, store) = started().await;
    let leads = vec![
        AGENT_CLIENT.to_owned(),
        AGENT_EVENTS.to_owned(),
        "agent-sr-1".to_owned(),
    ];
    inject(
        &controls,
        ScenarioInput::LinkUp {
            recovery_paused: leads,
        },
    )
    .await;
    inject(
        &controls,
        ScenarioInput::LinkDown {
            agent_ids: vec![AGENT_EVENTS.into()],
        },
    )
    .await;
    let paused = store.pause_tree(MISSION_SEARCH).await.unwrap();
    assert_eq!(phase(&paused), v1::ReceiptPhase::Completed);
    let s = until(&store, |s| s.recovery_banner().is_some()).await;
    let rid = s.recovery_banner().unwrap().recovery_id;

    let request = v1::ResumeAllRequest {
        recovery_id: rid.clone(),
        lead_ids: vec![
            AGENT_CLIENT.into(),
            AGENT_EVENTS.into(),
            "agent-sr-1".into(),
            AGENT_PR_WATCH.into(),
        ],
        idempotency_key: akort_proto::new_request_id(),
    };
    inject(&controls, ScenarioInput::LoseNextReply).await;
    let first = store.resume_all_with(request.clone()).await.unwrap();
    assert_eq!(
        controls.dispatch_count("resume_all"),
        1,
        "lost reply replays the same key without dispatch"
    );
    assert_eq!(first.remaining_unresolved, 2);

    let mut statuses = Vec::new();
    let mut token = String::new();
    loop {
        let page = store
            .list_recovery_outcomes(v1::ListRecoveryOutcomesRequest {
                recovery_id: rid.clone(),
                idempotency_key: request.idempotency_key.clone(),
                page: Some(v1::PageRequest {
                    page_size: 1,
                    page_token: token,
                }),
            })
            .await
            .unwrap();
        assert_eq!(page.outcomes.len(), 1);
        statuses.extend(page.outcomes.iter().map(|o| {
            (
                o.lead_id.clone(),
                v1::RecoveryOutcomeStatus::try_from(o.status.unwrap()).unwrap(),
                o.error_class,
            )
        }));
        let info = page.page_info.unwrap();
        if !info.has_more {
            break;
        }
        token = info.next_page_token;
    }
    use v1::RecoveryOutcomeStatus::*;
    assert_eq!(
        statuses,
        [
            (AGENT_CLIENT.to_owned(), RecoveryOutcomeResumed, None),
            (
                AGENT_EVENTS.to_owned(),
                RecoveryOutcomeFailedRetryable,
                Some(v1::ErrorClass::TransientNetwork as i32)
            ),
            ("agent-sr-1".to_owned(), RecoveryOutcomeStillPaused, None),
            (AGENT_PR_WATCH.to_owned(), RecoveryOutcomeSkipped, None),
        ]
    );

    let mut changed = request.clone();
    changed.lead_ids.pop();
    assert!(matches!(
        client.resume_all(changed).await,
        Err(akort_client::ClientError::Conflict(_))
    ));

    let wait_rid = rid.clone();
    let s = until(&store, move |s| {
        s.recovery_batches
            .get(&wait_rid)
            .is_some_and(|b| b.unresolved_count == 2)
    })
    .await;
    assert_eq!(
        s.recovery_banner().unwrap().unresolved_count,
        2,
        "banner follows the confirmed batch"
    );

    inject(
        &controls,
        ScenarioInput::LinkUp {
            recovery_paused: vec![],
        },
    )
    .await;
    store.resume_tree(MISSION_SEARCH).await.unwrap();
    let retried = store.retry_unresolved(&rid).await.unwrap();
    assert_eq!(retried.len(), 1);
    assert_eq!(
        retried[0].outcomes.len(),
        2,
        "only unresolved leads, under a fresh key"
    );
    let wait_rid = rid.clone();
    until(&store, move |s| {
        s.recovery_batches
            .get(&wait_rid)
            .is_some_and(|b| b.unresolved_count == 0)
    })
    .await;
    assert!(store.snapshot().recovery_banner().is_none());
    store.close();
}

#[tokio::test]
async fn dismissing_the_banner_keeps_the_batch() {
    let (_client, controls, store) = started().await;
    inject(
        &controls,
        ScenarioInput::LinkUp {
            recovery_paused: vec![AGENT_CLIENT.into()],
        },
    )
    .await;
    let s = until(&store, |s| s.recovery_banner().is_some()).await;
    let rid = s.recovery_banner().unwrap().recovery_id;
    store.dismiss_recovery(&rid);
    let s = store.snapshot();
    assert!(s.recovery_banner().is_none());
    assert_eq!(s.recovery_batches[&rid].unresolved_count, 1);
    store.close();
}

#[test]
fn handles_are_shareable_across_ui_threads() {
    fn shareable<T: Send + Sync + 'static>() {}
    shareable::<AkortStore>();
    shareable::<StoreSnapshot>();
    shareable::<akort_client::ShadowControls>();
    shareable::<akort_client::GrpcTransport>();
}

#[tokio::test]
async fn starting_twice_keeps_one_stream() {
    let (_client, controls, store) = started().await;
    store.start();
    store
        .queue_message(THREAD_COORDINATOR, "one stream")
        .await
        .unwrap();
    until(&store, |s| {
        s.queue_view(THREAD_COORDINATOR)
            .iter()
            .filter(|q| !q.tentative)
            .count()
            == 3
    })
    .await;
    assert_eq!(controls.session_count(), 1);
    store.close();
}

#[tokio::test]
async fn grpc_mode_never_falls_back_to_shadow() {
    let connected = connect(BackendMode::Grpc {
        endpoint: "grpc://127.0.0.1:1".into(),
    })
    .await
    .unwrap();
    assert!(connected.shadow.is_none());
    let error = connected
        .client
        .list_missions(v1::ListMissionsRequest::default())
        .await
        .unwrap_err();
    assert!(
        error.is_transport(),
        "a down daemon is a transport error, not a Shadow session: {error:?}"
    );
    assert_eq!(BackendMode::parse("shadow").unwrap(), BackendMode::Shadow);
    assert!(BackendMode::parse("http://x").is_err());
}
