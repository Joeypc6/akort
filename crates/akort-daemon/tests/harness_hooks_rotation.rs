//! H3 is Wave 4: until rotation arming runs inside the settle transaction, a usage sample only advises.

mod common;

use std::sync::Arc;

use akort_daemon::clock::ManualClock;
use akort_daemon::fixture::at;
use akort_daemon::mcp::advisories::SampleSession;
use akort_daemon::mission::rotation::observe_in_tx;
use akort_daemon::state::AgentMeta;
use akort_daemon::{AkortDaemon, DaemonConfig, v1};
use common::TestDir;
use rusqlite::params;

const LEAD: &str = "agent-h3-lead";
const THREAD: &str = "thread-h3-lead";

#[tokio::test]
async fn an_over_cap_live_sample_persists_tokens_and_advises_but_arms_nothing() {
    let dir = TestDir::new("h3-sink-only");
    let daemon = AkortDaemon::open(
        DaemonConfig::new(dir.path()).with_clock(Arc::new(ManualClock::new(at(10, 50)))),
    )
    .expect("open daemon");
    daemon
        .host(|tx| {
            tx.put(v1::Agent {
                r#ref: Some(tx.make_ref("agents", LEAD, 1)),
                thread_id: THREAD.into(),
                role_key: "lead".into(),
                state: Some(v1::AgentState::Running as i32),
                ..Default::default()
            });
            tx.internal().agents.insert(
                LEAD.into(),
                AgentMeta {
                    turn_id: "turn-1".into(),
                    turn_generation: 1,
                    ..Default::default()
                },
            );
            tx.put(v1::Pin {
                r#ref: Some(tx.make_ref("pins", LEAD, 1)),
                agent_id: LEAD.into(),
                route: Some(v1::RouteTarget {
                    harness_key: "claude".into(),
                    model_key: "opus".into(),
                    ..Default::default()
                }),
                account_key: "acct".into(),
                generation: 3,
                ..Default::default()
            });
            tx.sql
                .execute(
                    "INSERT INTO session_handles (agent_id, harness_key, provider_key, account_key, state, session_gen)
                     VALUES (?1, 'claude', 'anthropic', 'acct', 'warm', 2)",
                    params![LEAD],
                )
                .unwrap();
            Ok(())
        })
        .await
        .unwrap()
        .unwrap();
    let live = SampleSession {
        harness_key: "claude".into(),
        provider_key: "anthropic".into(),
        account_key: "acct".into(),
        session_gen: 2,
    };
    let outcome = daemon
        .host(move |tx| observe_in_tx(tx, LEAD, 230_000, Some(&live)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.advised_gen, Some(1));
    assert_eq!(outcome.recorded, None);
    let meta = daemon.read(|s| s.internal.agents.get(LEAD).cloned().unwrap());
    assert_eq!(meta.last_context_tokens, 230_000);
    assert_eq!(meta.rotation, None, "no intent is armed anywhere");
    let advisories = daemon.read(|s| {
        s.rows::<v1::TranscriptItem>()
            .values()
            .filter(|i| i.thread_id == THREAD)
            .filter(|i| {
                matches!(&i.body, Some(v1::transcript_item::Body::Marker(m)) if m.label.starts_with("Advisory:"))
            })
            .count()
    });
    assert_eq!(advisories, 1);
    daemon.shutdown();
}
