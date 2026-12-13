use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use akort_client::shadow::atlas::*;
use akort_client::{BackendMode, DeviceScope, ScenarioInput, connect};
use akort_mobile_ffi::{
    MobileAccountDrainPolicy, MobileAccountLifecycleStatus, MobileApprovalDecision,
    MobileConnectionState, MobileDeviceStorage, MobileError, MobileReceiptPhase,
    MobileRequestAnswer, MobileSession, MobileSteerMethod,
};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(5);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("akort-mobile-ffi-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scope() -> DeviceScope {
    DeviceScope {
        environment_id: ENV_LOCAL.to_owned(),
        principal_id: "principal-mobile".to_owned(),
        device_id: "device-outbox-test".to_owned(),
    }
}

#[test]
fn offline_queue_persists_across_session_recreation_with_single_idempotent_delivery() {
    let dir = TempDir::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let connected = rt.block_on(connect(BackendMode::Shadow)).unwrap();
    let controls = connected.shadow.clone().unwrap();

    let storage1 = Arc::new(MobileDeviceStorage::file_backed(dir.path()).unwrap());
    let session1 =
        MobileSession::from_connected(connected.clone(), scope(), storage1, 200).unwrap();
    session1
        .wait_until(
            |s| s.connection == MobileConnectionState::Live && !s.missions.is_empty(),
            TIMEOUT,
        )
        .unwrap();

    session1.set_offline(true);
    let pending_receipt = session1
        .queue_message(
            THREAD_COORDINATOR.to_owned(),
            "Verify offline queue survives restart".to_owned(),
        )
        .unwrap();
    assert_eq!(pending_receipt.phase, MobileReceiptPhase::PendingOffline);
    let parsed = Uuid::parse_str(&pending_receipt.client_request_id).unwrap();
    assert_eq!(parsed.get_version_num(), 7);
    assert_eq!(session1.outbox_pending_count(), 1);
    assert_eq!(controls.dispatch_count("queue"), 0);

    // Simulate process restart by closing and dropping Session 1.
    session1.close();
    drop(session1);

    // Recreate Session 2 with a fresh MobileDeviceStorage reading the same directory.
    let storage2 = Arc::new(MobileDeviceStorage::file_backed(dir.path()).unwrap());
    let session2 =
        MobileSession::from_connected(connected.clone(), scope(), storage2, 200).unwrap();
    session2
        .wait_until(
            |s| s.connection == MobileConnectionState::Live && !s.missions.is_empty(),
            TIMEOUT,
        )
        .unwrap();

    assert_eq!(session2.outbox_pending_count(), 1);
    let snap2 = session2.snapshot();
    assert_eq!(snap2.outbox.len(), 1);
    assert_eq!(
        snap2.outbox[0].client_request_id,
        pending_receipt.client_request_id
    );

    let flushed = session2.flush_outbox().unwrap();
    assert_eq!(flushed.len(), 1);
    assert_eq!(
        flushed[0].client_request_id,
        pending_receipt.client_request_id
    );
    assert_eq!(flushed[0].phase, MobileReceiptPhase::Completed);
    assert_eq!(session2.outbox_pending_count(), 0);
    assert_eq!(controls.dispatch_count("queue"), 1);

    // Flushing again produces zero duplicate receipts or dispatches.
    let second_flush = session2.flush_outbox().unwrap();
    assert!(second_flush.is_empty());
    assert_eq!(controls.dispatch_count("queue"), 1);

    // Verify lost reply during online queue submission reconciles without duplicate dispatch.
    rt.block_on(controls.inject(ScenarioInput::LoseNextReply))
        .unwrap();
    let online_receipt = session2
        .queue_message(THREAD_COORDINATOR.to_owned(), "Lost reply check".to_owned())
        .unwrap();
    assert_eq!(online_receipt.phase, MobileReceiptPhase::Completed);
    assert_eq!(controls.dispatch_count("queue"), 2);

    session2.close();
}

#[test]
fn offline_approvals_steers_and_unsafe_mutations_are_explicitly_rejected() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let connected = rt.block_on(connect(BackendMode::Shadow)).unwrap();
    let session = MobileSession::from_connected(
        connected,
        scope(),
        Arc::new(MobileDeviceStorage::in_memory()),
        200,
    )
    .unwrap();
    session
        .wait_until(|s| s.connection == MobileConnectionState::Live, TIMEOUT)
        .unwrap();

    session.set_offline(true);

    let approval_err = session
        .answer_request(
            REQUEST_REFRESH.to_owned(),
            MobileRequestAnswer::Approval {
                decision: MobileApprovalDecision::AllowOnce,
            },
        )
        .unwrap_err();
    assert!(matches!(
        approval_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    let steer_err = session
        .steer_agent(
            AGENT_MAP_VIEW.to_owned(),
            "turn-1".to_owned(),
            MobileSteerMethod::SendNow,
            Some("change course".to_owned()),
            None,
        )
        .unwrap_err();
    assert!(matches!(
        steer_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    let send_err = session
        .send_message(THREAD_COORDINATOR.to_owned(), "send now".to_owned())
        .unwrap_err();
    assert!(matches!(
        send_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    let stop_err = session
        .stop_agent(AGENT_MAP_VIEW.to_owned(), "turn-1".to_owned())
        .unwrap_err();
    assert!(matches!(
        stop_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    let pause_err = session.pause_tree(MISSION_LIVE.to_owned()).unwrap_err();
    assert!(matches!(
        pause_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    let account_err = session
        .set_account_status(
            HARNESS_CODEX.to_owned(),
            ACCOUNT_NORTH.to_owned(),
            MobileAccountLifecycleStatus::Draining,
            MobileAccountDrainPolicy::KeepPins,
        )
        .unwrap_err();
    assert!(matches!(
        account_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    let flush_err = session.flush_outbox().unwrap_err();
    assert!(matches!(
        flush_err,
        MobileError::OfflineActionForbidden { .. }
    ));

    assert_eq!(session.outbox_pending_count(), 0);
    session.close();
}
