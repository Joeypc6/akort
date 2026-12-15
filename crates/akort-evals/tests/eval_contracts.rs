use std::collections::BTreeSet;
use std::sync::Arc;

use akort_daemon::authz::CanonicalRole;
use akort_daemon::clock::ManualClock;
use akort_daemon::fixture::{at, ids};
use akort_daemon::mcp::preamble::{DocHint, DocKind, MAX_DOC_HINT_TOKENS};
use akort_daemon::mcp::{
    DeltaPreambleBuilder, HARD_SECTION_LIMIT_BYTES, MAX_DELTA_PREAMBLE_TOKENS, MAX_SECTION_BYTES,
    PreambleResult, RoleInstructionContext, build_role_instructions, estimate_tokens,
    initialize_cursors_at_head,
};
use akort_daemon::{AkortDaemon, DaemonConfig, v1};
use akort_evals::{
    ADAPTERS, EXPECTED_COUNTS, is_coordinator, listed_tool_names, listed_tools, role_tools_case,
    schema_token_cap, schema_tokens,
};

const NARROW_SCHEMA_CAP: usize = 1_500;
const COORDINATOR_SCHEMA_CAP: usize = 2_800;
const DOC_BODY_SENTINEL: &str = "ARCHITECTURE-DOC-BODY-SENTINEL-";

#[test]
fn tools_list_matches_the_hand_transcribed_list_for_every_role_and_adapter() {
    let expected = role_tools_case();
    assert_eq!(expected.len(), CanonicalRole::ALL.len());
    for adapter in ADAPTERS {
        for (role, count) in CanonicalRole::ALL.into_iter().zip(EXPECTED_COUNTS) {
            let want: BTreeSet<String> = expected
                .get(role.as_str())
                .unwrap_or_else(|| panic!("role_tools.json lacks {}", role.as_str()))
                .iter()
                .cloned()
                .collect();
            let instructions = build_role_instructions(role, &[adapter]);
            instructions.verify_bounds().expect("bounds");
            let got = listed_tool_names(role);
            assert_eq!(
                got,
                want,
                "{adapter}/{}: missing {:?}, extra {:?}",
                role.as_str(),
                want.difference(&got).collect::<Vec<_>>(),
                got.difference(&want).collect::<Vec<_>>()
            );
            assert_eq!(got.len(), count, "{adapter}/{}", role.as_str());
            assert_eq!(listed_tools(role).len(), count, "{}", role.as_str());
        }
    }
}

#[test]
fn every_instruction_section_is_under_the_hard_byte_limit() {
    const { assert!(MAX_SECTION_BYTES < HARD_SECTION_LIMIT_BYTES && HARD_SECTION_LIMIT_BYTES == 4_000) };
    let ctx = RoleInstructionContext {
        mission_id: ids::MISSION_LIVE.into(),
        agent_id: ids::AGENT_COORDINATOR.into(),
        thread_id: "thread-1".into(),
        depth: 1,
        worktree_path: Some("/work/lane".into()),
        owned_files: (0..400)
            .map(|i| format!("crates/x/src/file_{i:03}.rs"))
            .collect(),
        stages: vec![],
    };
    for adapter in ADAPTERS {
        for role in CanonicalRole::ALL {
            let instructions = build_role_instructions(role, &[adapter]).with_session_context(&ctx);
            instructions.verify_bounds().expect("bounds");
            for section in &instructions.sections {
                assert!(
                    section.byte_len() < 4_000 && section.byte_len() <= MAX_SECTION_BYTES,
                    "{adapter}/{}/{} is {} bytes",
                    role.as_str(),
                    section.id,
                    section.byte_len()
                );
            }
        }
    }
}

#[test]
fn schema_tokens_stay_under_the_role_caps() {
    assert_eq!(schema_token_cap(CanonicalRole::Lead), COORDINATOR_SCHEMA_CAP);
    assert_eq!(schema_token_cap(CanonicalRole::Tester), NARROW_SCHEMA_CAP);
    eprintln!("role                         tools  tokens  cap   headroom");
    for role in CanonicalRole::ALL {
        let tokens = schema_tokens(role);
        let cap = if is_coordinator(role) {
            COORDINATOR_SCHEMA_CAP
        } else {
            NARROW_SCHEMA_CAP
        };
        eprintln!(
            "{:<28} {:>5} {:>7} {:>5} {:>8}",
            role.as_str(),
            listed_tools(role).len(),
            tokens,
            cap,
            cap as i64 - tokens as i64
        );
        assert!(
            tokens <= cap,
            "{} schema is {tokens} tokens, cap {cap}",
            role.as_str()
        );
    }
}

#[tokio::test]
async fn delta_preamble_stays_within_the_token_cap() {
    const AGENT: &str = "agent-w001";
    assert!(MAX_DELTA_PREAMBLE_TOKENS <= 512);
    let dir = std::env::temp_dir().join(format!("akort-evals-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let daemon = AkortDaemon::open(
        DaemonConfig::new(&dir)
            .with_clock(Arc::new(ManualClock::new(at(10, 50))))
            .with_atlas_seed(),
    )
    .expect("open seeded daemon");
    initialize_cursors_at_head(&daemon, AGENT).await.expect("init");
    for i in 0..45u64 {
        daemon
            .host(move |tx| {
                let mut node = tx
                    .get::<v1::PlanNode>(ids::NODE_MAP_VIEW)
                    .cloned()
                    .expect("node");
                node.revision += 1;
                node.title = Some(format!("Map view update iteration {i:02} with extra detail"));
                tx.put(node);
                Ok(())
            })
            .await
            .expect("host")
            .expect("normal event");
    }
    daemon
        .host(|tx| {
            let mut mission = tx
                .get::<v1::Mission>(ids::MISSION_LIVE)
                .cloned()
                .expect("mission");
            mission.pause_phase = Some(v1::PausePhase::Paused as i32);
            tx.put(mission);
            Ok(())
        })
        .await
        .expect("host")
        .expect("critical event");
    let built = DeltaPreambleBuilder::new()
        .build(&daemon, AGENT, Some(daemon.stream_epoch()))
        .await
        .expect("delta");
    let PreambleResult::Delta { ref text, .. } = built else {
        panic!("expected a delta, got {built:?}");
    };
    let tokens = estimate_tokens(text);
    eprintln!("delta preamble: {} bytes, {tokens} tokens", text.len());
    assert!(
        tokens <= 512 && built.estimated_tokens() <= 512,
        "{tokens} tokens"
    );
    daemon.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn turn_one_header_carries_no_doc_bodies() {
    let hints = [
        DocHint {
            id: "doc-invariants".into(),
            summary: "no shared mutable state".into(),
            kind: DocKind::Invariant,
        },
        DocHint {
            id: "doc-background".into(),
            summary: "history".into(),
            kind: DocKind::Background,
        },
    ];
    let ctx = RoleInstructionContext {
        mission_id: ids::MISSION_LIVE.into(),
        agent_id: ids::AGENT_COORDINATOR.into(),
        thread_id: "thread-1".into(),
        depth: 1,
        worktree_path: Some("/work/lane".into()),
        owned_files: vec!["crates/x/src/a.rs".into()],
        stages: vec![],
    };
    for adapter in ADAPTERS {
        for role in CanonicalRole::ALL {
            let instructions = build_role_instructions(role, &[adapter])
                .with_session_context(&ctx)
                .with_doc_hints(&hints);
            let rendered = instructions.render();
            assert!(!rendered.contains(DOC_BODY_SENTINEL));
            assert!(!rendered.contains("<roles>"), "{} dumps a role catalog", role.as_str());
            let pointer = instructions
                .sections
                .iter()
                .find(|s| s.id == "matching_doc_ids")
                .expect("doc pointer section");
            assert!(
                estimate_tokens(&pointer.body) <= MAX_DOC_HINT_TOKENS,
                "{}: {} tokens",
                role.as_str(),
                estimate_tokens(&pointer.body)
            );
            assert!(pointer.body.contains("[kind=invariant] doc-invariants"));
            assert!(!instructions.static_prefix().contains("doc-invariants"));
            assert!(!instructions.static_prefix().contains("Matching Docs"));
        }
    }
}

#[test]
fn review_submit_has_no_free_text_verdict() {
    const FREE_TEXT_NAMES: [&str; 8] = [
        "verdict_text",
        "verdict_reason",
        "comment",
        "comments",
        "notes",
        "rationale",
        "free_text",
        "review_text",
    ];
    fn walk(value: &serde_json::Value, found: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Object(props)) = map.get("properties") {
                    found.extend(props.keys().cloned());
                }
                map.values().for_each(|v| walk(v, found));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    for role in [CanonicalRole::Reviewer, CanonicalRole::SpecReviewer] {
        let tool = listed_tools(role)
            .into_iter()
            .find(|t| t.name == "akort.review_submit")
            .expect("review_submit is mounted");
        let verdict = &tool.input_schema["properties"]["verdict"];
        let allowed: BTreeSet<&str> = verdict["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("verdict must be an enum: {verdict}"))
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(allowed, BTreeSet::from(["approve", "request_changes", "reject"]));
        let mut names = Vec::new();
        walk(&tool.input_schema, &mut names);
        for name in names {
            assert!(!FREE_TEXT_NAMES.contains(&name.as_str()), "free-text field {name}");
        }
    }
}
