mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use akort_daemon::fixture::ids;
use akort_daemon::remote::{LoopbackPeer, ToolCall, ToolExecutor, ToolOutcome};
use akort_daemon::v1;
use akort_daemon::{AkortDaemon, Io};
use common::*;

#[derive(Default)]
struct CountingExecutor(AtomicUsize);

impl ToolExecutor for CountingExecutor {
    fn execute(&self, call: ToolCall) -> Io<'_, Result<String, String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(format!("{} applied", call.tool_key)) })
    }
}

async fn spawn_researcher(daemon: &AkortDaemon) -> String {
    let receipt = daemon
        .submit(
            &owner(),
            v1::SpawnRequest {
                meta: meta(mission(ids::MISSION_LIVE), 0),
                parent_id: ids::AGENT_COORDINATOR.into(),
                role_key: ids::ROLE_PROBE.into(),
                stages_ref: Some(v1::Ref {
                    kind: "stages".into(),
                    id: "guided".into(),
                    ..Default::default()
                }),
                route_ref: None,
                wave_id: None,
            },
        )
        .await
        .expect("spawn");
    assert_accepted(&receipt);
    receipt.result.expect("agent ref").id
}

#[tokio::test]
async fn remote_inference_fallback_keeps_execution_and_ledger_on_origin() {
    let local_dir = TestDir::new("origin");
    let studio_dir = TestDir::new("studio");
    let clock = clock();
    let local = open_seeded(&local_dir, clock.clone());
    install_probe_policy(&local).await;
    let studio = open_plain(&studio_dir, ids::ENV_STUDIO, clock.clone());
    let linked = studio
        .submit(
            &owner(),
            v1::LinkEnvironmentRequest {
                meta: meta(target(ids::ENV_STUDIO), 0),
                route_ref: Some(v1::Ref {
                    kind: "tailscale".into(),
                    id: "local.tailnet.ts.net".into(),
                    revision: 0,
                    environment_id: ids::ENV_LOCAL.into(),
                }),
            },
        )
        .await
        .expect("link origin");
    assert_accepted(&linked);

    let agent_id = spawn_researcher(&local).await;
    let pin = local
        .read(|s| s.get::<v1::Pin>(&agent_id).cloned())
        .expect("pin");
    assert_eq!(
        (pin.generation, pin.account_key.as_str()),
        (1, ids::ACCOUNT_CLAUDE_MAX)
    );
    assert_eq!(
        pin.route.as_ref().map(|r| r.harness_key.as_str()),
        Some("claude")
    );

    // Studio commits the slot but its acknowledgment is lost; the origin retries the same key.
    let peer = LoopbackPeer::new(studio.clone());
    peer.drop_next_acks(1);
    let remote_pin = local
        .fallback_to_remote_inference(&agent_id, 3, Some(v1::ErrorClass::ProviderOutage), &peer)
        .await
        .expect("remote fallback");
    assert_eq!(remote_pin.generation, 2);
    let route = remote_pin.route.clone().expect("route");
    assert_eq!(route.environment_id, ids::ENV_STUDIO);
    assert_eq!(
        route.execution_mode,
        Some(v1::RouteExecutionMode::RemoteInferenceLocalExecution as i32)
    );
    let lease_id = remote_pin
        .inference_slot_lease_id
        .clone()
        .expect("slot lease");
    assert_eq!(
        count(&studio, "SELECT COUNT(*) FROM inference_slot_leases"),
        1,
        "one lease despite the lost ack"
    );
    assert_eq!(
        count(&local, "SELECT COUNT(*) FROM inference_slot_leases"),
        0
    );
    assert_eq!(
        count(
            &local,
            "SELECT COUNT(*) FROM outbox WHERE kind = 'inference_slot_reserve' AND state = 'done'"
        ),
        1
    );

    // The inference host proposes the same tool call twice; the origin executes it once.
    let executor = CountingExecutor::default();
    let turn_id = local
        .read(|s| s.internal.agents.get(&agent_id).map(|m| m.turn_id.clone()))
        .expect("turn");
    let call = ToolCall {
        agent_id: agent_id.clone(),
        turn_id,
        call_id: "call-apply-eta".into(),
        tool_key: "edit_file".into(),
        arguments: "{\"path\":\"src/delivery/eta.rs\"}".into(),
    };
    let first = local
        .apply_tool_proposal(call.clone(), &executor)
        .await
        .expect("first proposal");
    assert!(matches!(first, ToolOutcome::Executed(_)));
    let redelivered = local
        .apply_tool_proposal(call.clone(), &executor)
        .await
        .expect("redelivered");
    assert!(matches!(redelivered, ToolOutcome::Reused(_)));
    assert_eq!(
        executor.0.load(Ordering::SeqCst),
        1,
        "exactly one tool execution"
    );
    assert_eq!(
        count(
            &local,
            "SELECT COUNT(*) FROM tool_results WHERE executed_on = 'env-local'"
        ),
        1
    );
    assert_eq!(count(&studio, "SELECT COUNT(*) FROM tool_results"), 0);
    assert_eq!(
        count(&studio, "SELECT COUNT(*) FROM effect_ledger"),
        0,
        "Studio never writes the effect ledger"
    );

    // Authority never moved: execution host, owner epoch and handoff fence are unchanged.
    let execution_env = local.read(|s| {
        s.get::<v1::Agent>(&agent_id)
            .map(|a| a.execution_environment_id.clone())
    });
    assert_eq!(execution_env.as_deref(), Some(ids::ENV_LOCAL));
    let owner_epoch =
        local.read(|s| akort_daemon::remote::mission_owner_epoch(s, ids::MISSION_LIVE));
    assert_eq!(owner_epoch, Some((1, ids::ENV_LOCAL.to_owned())));
    assert!(local.read(|s| s.tables.handoffs.is_empty()));
    assert!(studio.read(|s| s.tables.handoffs.is_empty()));

    // Failback with a lost release acknowledgment releases the one lease idempotently.
    peer.drop_next_acks(1);
    let back = local
        .failback_from_remote(&agent_id, &peer)
        .await
        .expect("failback");
    assert_eq!(back.generation, 3);
    assert_eq!(
        back.route.as_ref().map(|r| r.harness_key.as_str()),
        Some("claude")
    );
    assert!(back.inference_slot_lease_id.is_none());
    assert_eq!(
        count(
            &studio,
            &format!(
                "SELECT COUNT(*) FROM inference_slot_leases WHERE lease_id = '{lease_id}' AND state = 'released'"
            )
        ),
        1
    );
    assert_eq!(
        count(&studio, "SELECT COUNT(*) FROM inference_slot_leases"),
        1
    );
    let after = local
        .apply_tool_proposal(call, &executor)
        .await
        .expect("after failback");
    assert!(matches!(after, ToolOutcome::Reused(_)));
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);
    let route_kinds: Vec<i32> = local.read(|s| {
        let mut events: Vec<&v1::RouteEvent> = s
            .tables
            .route_events
            .values()
            .filter(|e| e.agent_id == agent_id)
            .collect();
        events.sort_by_key(|e| e.pin_generation);
        events.iter().filter_map(|e| e.kind).collect()
    });
    assert_eq!(
        route_kinds,
        [
            v1::RouteEventKind::Pinned as i32,
            v1::RouteEventKind::Rollover as i32,
            v1::RouteEventKind::Failback as i32
        ]
    );
}

#[tokio::test]
async fn route_execution_mode_must_match_the_hosts() {
    let dir = TestDir::new("modes");
    let daemon = open_seeded(&dir, clock());
    install_probe_policy(&daemon).await;
    let mismatched = v1::FallbackEntry {
        r#ref: None,
        ordinal: 1,
        route: Some(v1::RouteTarget {
            environment_id: ids::ENV_STUDIO.into(),
            harness_key: ids::HARNESS_LOCAL_V1.into(),
            model_key: ids::MODEL_QWEN.into(),
            pool_key: ids::POOL_STUDIO_GPU.into(),
            effort_key: None,
            execution_mode: Some(v1::RouteExecutionMode::LocalExecution as i32),
        }),
        trigger_override: None,
    };
    assert!(
        daemon
            .set_fallback_chain(POLICY_PROBE, vec![mismatched.clone()])
            .await
            .is_err()
    );
    let mut missing_mode = mismatched;
    missing_mode.route.as_mut().expect("route").execution_mode = None;
    assert!(
        daemon
            .set_fallback_chain(POLICY_PROBE, vec![missing_mode])
            .await
            .is_err()
    );
    let chain = daemon.read(|s| {
        s.tables
            .fallback_entries
            .keys()
            .filter(|key| key.starts_with("chain-policy-probe/"))
            .count()
    });
    assert_eq!(chain, 3, "rejected chains leave the committed chain intact");
}
