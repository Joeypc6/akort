mod common;

use std::sync::Arc;

use akort_daemon::fixture::ids;
use akort_daemon::mcp::tools::dispatch_builtin_tool;
use akort_daemon::mcp::{ExternalMcpServerSpec, ExternalMcpTransport};
use akort_daemon::mission::control;
use akort_daemon::mission::watchers::run_due;
use akort_daemon::state::WaveMeta;
use akort_daemon::{Actor, AkortDaemon, PeerTransport, v1};
use common::*;
use serde_json::json;

const LANE: &str = ids::NODE_MAP_VIEW;
const ATTEMPT: &str = "attempt-map-view-01";

fn seeded(name: &str) -> (TestDir, Arc<AkortDaemon>) {
    let dir = TestDir::new(name);
    let daemon = open_seeded(&dir, clock());
    (dir, daemon)
}

fn as_actor(actor: &Actor) -> Option<v1::CommandMeta> {
    let mut command = meta(mission(ids::MISSION_LIVE), 0);
    if let Some(m) = command.as_mut() {
        m.device_id = actor.device.clone();
    }
    command
}

async fn agent_actor(daemon: &AkortDaemon, token: &str, agent: &str, role: &str) -> Actor {
    let pin_agent = agent.to_owned();
    let pin_generation = daemon
        .host(move |tx| {
            if let Some(pin) = tx.get::<v1::Pin>(&pin_agent) {
                return Ok(pin.generation);
            }
            let generation = akort_daemon::mcp::auth::next_pin_generation(tx, &pin_agent, 1)?;
            let pin_ref = tx.make_ref("pins", &pin_agent, generation);
            tx.put(v1::Pin {
                r#ref: Some(pin_ref.clone()),
                agent_id: pin_agent.clone(),
                generation,
                ..Default::default()
            });
            if let Some(mut row) = tx.get::<v1::Agent>(&pin_agent).cloned() {
                row.pin_ref = Some(pin_ref);
                tx.put(row);
            }
            Ok(generation)
        })
        .await
        .expect("host")
        .expect("pin");
    let owner_epoch = daemon.read(|s| {
        s.internal
            .missions
            .get(ids::MISSION_LIVE)
            .map_or(1, |m| m.owner_epoch)
    });
    let bearer = format!("akort-agent:{token}:a1b2c3d4e5f60718293a4b5c6d7e8f90");
    let digest = akort_daemon::authz::token_digest_hex(&bearer);
    let (token, agent, role) = (token.to_owned(), agent.to_owned(), role.to_owned());
    daemon
        .host(move |tx| {
            tx.sql
                .execute(
                    "INSERT INTO agent_tokens (token_id, agent_id, role_key, mission_id, owner_epoch, pin_generation, secret_digest, revoked)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    rusqlite::params![
                        token,
                        agent,
                        role,
                        ids::MISSION_LIVE,
                        owner_epoch as i64,
                        pin_generation as i64,
                        digest
                    ],
                )
                .map_err(|_| akort_daemon::error::issue(v1::IssueCode::Unsupported))?;
            Ok(())
        })
        .await
        .expect("host")
        .expect("token");
    daemon
        .authenticate_request(None, None, Some(&bearer), PeerTransport::UnixSocket)
        .await
        .expect("authenticate agent")
}

/// Seeds one stage with `(check_id, expected_kind)` required checks.
async fn seed_stage(
    daemon: &AkortDaemon,
    stage_id: &'static str,
    owner: (&'static str, &'static str),
    checks: &'static [(&'static str, &'static str)],
) {
    daemon
        .host(move |tx| {
            tx.put(v1::Stage {
                r#ref: Some(tx.make_ref("stages", stage_id, 1)),
                owner: Some(tx.make_ref(owner.0, owner.1, 1)),
                ordinal: 1,
                name: stage_id.into(),
                ..Default::default()
            });
            for (index, (check_id, kind)) in checks.iter().enumerate() {
                tx.put(v1::StageCheck {
                    r#ref: Some(tx.make_ref("stage_checks", check_id, 1)),
                    stage_id: stage_id.into(),
                    ordinal: index as u64 + 1,
                    name: (*check_id).into(),
                    expected_kind: (*kind).into(),
                    required: true,
                    ..Default::default()
                });
            }
            Ok(())
        })
        .await
        .expect("host")
        .expect("seed stage");
}

fn attestation_ref(id: &str) -> v1::Ref {
    v1::Ref {
        kind: "attestations".into(),
        id: id.into(),
        revision: 1,
        ..Default::default()
    }
}

async fn update_stage(
    daemon: &AkortDaemon,
    actor: &Actor,
    check_id: &str,
    evidence: Option<v1::Ref>,
    waive: Option<&str>,
) -> v1::Receipt {
    daemon
        .submit(
            actor,
            v1::UpdateStageRequest {
                meta: as_actor(actor),
                check_id: check_id.into(),
                evidence_ref: evidence,
                waive_reason: waive.map(str::to_owned),
            },
        )
        .await
        .expect("submit")
}

fn check(daemon: &AkortDaemon, id: &str) -> v1::StageCheck {
    daemon.read(|s| s.get::<v1::StageCheck>(id).cloned().expect("check"))
}

#[tokio::test]
async fn stage_evidence_binds_to_the_current_attempt_revision_and_kind() {
    let (_dir, daemon) = seeded("stage-binding");
    seed_stage(
        &daemon,
        "stage-bind",
        ("plan_nodes", LANE),
        &[("check-verify", "verification"), ("check-art", "artifact")],
    )
    .await;
    let owner = owner();
    let good = attestation_ref(ATTEMPT);

    let wrong_kind = v1::Ref {
        kind: "artifacts".into(),
        ..good.clone()
    };
    assert_rejected(
        &update_stage(&daemon, &owner, "check-verify", Some(wrong_kind), None).await,
        v1::IssueCode::InvalidArgument,
    );
    assert_rejected(
        &update_stage(
            &daemon,
            &owner,
            "check-verify",
            Some(attestation_ref("attempt-from-an-older-head")),
            None,
        )
        .await,
        v1::IssueCode::StaleTurn,
    );
    assert_rejected(
        &update_stage(&daemon, &owner, "check-verify", None, None).await,
        v1::IssueCode::InvalidArgument,
    );

    daemon
        .host(|tx| {
            tx.internal()
                .nodes
                .get_mut(LANE)
                .and_then(|meta| meta.attestation.as_mut())
                .expect("attestation")
                .passed = None;
            Ok(())
        })
        .await
        .expect("host")
        .expect("unsettle");
    assert_rejected(
        &update_stage(&daemon, &owner, "check-verify", Some(good.clone()), None).await,
        v1::IssueCode::GateBlocked,
    );

    daemon
        .host(|tx| {
            tx.internal()
                .nodes
                .get_mut(LANE)
                .and_then(|meta| meta.attestation.as_mut())
                .expect("attestation")
                .passed = Some(true);
            let mut node = tx.get::<v1::PlanNode>(LANE).cloned().expect("node");
            node.evidence_revision += 1;
            tx.put(node);
            Ok(())
        })
        .await
        .expect("host")
        .expect("evidence moved on");
    assert_rejected(
        &update_stage(&daemon, &owner, "check-verify", Some(good.clone()), None).await,
        v1::IssueCode::StaleTurn,
    );

    daemon
        .host(|tx| {
            let mut node = tx.get::<v1::PlanNode>(LANE).cloned().expect("node");
            node.evidence_revision -= 1;
            tx.put(node);
            Ok(())
        })
        .await
        .expect("host")
        .expect("evidence restored");
    let move_head = |head: &'static str| {
        daemon.host(move |tx| {
            let mut pr = tx.get::<v1::PullRequest>(ids::PR_248).cloned().expect("pr");
            pr.head_sha = head.into();
            tx.put(pr);
            Ok(())
        })
    };
    move_head("a-newer-head")
        .await
        .expect("host")
        .expect("push");
    assert_rejected(
        &update_stage(&daemon, &owner, "check-verify", Some(good.clone()), None).await,
        v1::IssueCode::StaleTurn,
    );
    move_head(ids::HEAD_248)
        .await
        .expect("host")
        .expect("revert");
    assert_accepted(&update_stage(&daemon, &owner, "check-verify", Some(good), None).await);
    let satisfied = check(&daemon, "check-verify");
    assert!(satisfied.satisfied && satisfied.verified_by.is_some());
    assert_eq!(
        daemon.read(|s| s
            .get::<v1::Stage>("stage-bind")
            .map(|s| (s.satisfied, s.required))),
        Some((1, 2))
    );

    assert_rejected(
        &update_stage(
            &daemon,
            &owner,
            "check-art",
            Some(attestation_ref("not-an-artifact")),
            None,
        )
        .await,
        v1::IssueCode::InvalidArgument,
    );
    let artifact = |id: &str| v1::Ref {
        kind: "artifacts".into(),
        id: id.into(),
        revision: 1,
        ..Default::default()
    };
    assert_rejected(
        &update_stage(
            &daemon,
            &owner,
            "check-art",
            Some(artifact("art-missing")),
            None,
        )
        .await,
        v1::IssueCode::InvalidArgument,
    );
    daemon
        .host(|tx| {
            for (id, author) in [
                ("art-same-author-elsewhere", ids::AGENT_MAP_VIEW),
                ("art-authored-only", ids::AGENT_MAP_VIEW),
                ("art-linked", "host"),
            ] {
                tx.put(v1::Artifact {
                    r#ref: Some(tx.make_ref("artifacts", id, 1)),
                    author_id: author.into(),
                    ..Default::default()
                });
            }
            tx.internal()
                .nodes
                .get_mut(LANE)
                .and_then(|meta| meta.attestation.as_mut())
                .expect("attestation")
                .artifact_ref = Some("art-linked".into());
            tx.internal()
                .nodes
                .get_mut(ids::NODE_LOCATION_STREAM)
                .expect("other lane")
                .attestation = Some(akort_daemon::state::Attestation {
                artifact_ref: Some("art-same-author-elsewhere".into()),
                ..Default::default()
            });
            Ok(())
        })
        .await
        .expect("host")
        .expect("artifacts");
    for unbound in ["art-authored-only", "art-same-author-elsewhere"] {
        assert_rejected(
            &update_stage(&daemon, &owner, "check-art", Some(artifact(unbound)), None).await,
            v1::IssueCode::InvalidArgument,
        );
    }
    assert_accepted(
        &update_stage(
            &daemon,
            &owner,
            "check-art",
            Some(artifact("art-linked")),
            None,
        )
        .await,
    );

    daemon
        .host(|tx| control::reopen_checks_for(tx, LANE))
        .await
        .expect("host")
        .expect("reopen");
    let reopened = check(&daemon, "check-verify");
    assert!(
        !reopened.satisfied && reopened.verified_by.is_none() && reopened.evidence_ref.is_none()
    );
    assert!(
        check(&daemon, "check-art").satisfied,
        "only verification checks reopen"
    );
    assert_eq!(
        daemon.read(|s| s.get::<v1::Stage>("stage-bind").map(|s| s.satisfied)),
        Some(1)
    );
    shutdown(daemon);
}

#[tokio::test]
async fn a_lane_without_a_pr_verifies_against_its_own_attestation_tuple() {
    let (_dir, daemon) = seeded("stage-no-pr");
    let lane = ids::NODE_MOBILE_BUNDLE;
    assert_eq!(
        daemon.read(|s| s
            .rows::<v1::PullRequest>()
            .values()
            .filter(|pr| pr.lane_id == lane)
            .count()),
        0,
        "the lane has no PR"
    );
    seed_stage(
        &daemon,
        "stage-no-pr",
        ("plan_nodes", lane),
        &[("check-no-pr", "verification")],
    )
    .await;
    daemon
        .host(move |tx| {
            let evidence_revision = tx
                .get::<v1::PlanNode>(lane)
                .map(|node| node.evidence_revision)
                .expect("node");
            tx.internal().nodes.get_mut(lane).expect("meta").attestation =
                Some(akort_daemon::state::Attestation {
                    head_sha: "deadbeef".into(),
                    attempt_id: "attempt-no-pr".into(),
                    passed: Some(true),
                    evidence_revision,
                    ..Default::default()
                });
            Ok(())
        })
        .await
        .expect("host")
        .expect("attest");
    let owner = owner();
    assert_rejected(
        &update_stage(
            &daemon,
            &owner,
            "check-no-pr",
            Some(attestation_ref("attempt-old")),
            None,
        )
        .await,
        v1::IssueCode::StaleTurn,
    );
    assert_accepted(
        &update_stage(
            &daemon,
            &owner,
            "check-no-pr",
            Some(attestation_ref("attempt-no-pr")),
            None,
        )
        .await,
    );
    shutdown(daemon);
}

#[tokio::test]
async fn waivers_need_a_reason_and_a_coordinator_and_ownership_is_enforced() {
    let (_dir, daemon) = seeded("stage-waiver");
    seed_stage(
        &daemon,
        "stage-waive",
        ("agents", ids::AGENT_ROUTE_REPLAY),
        &[("check-waive", "artifact")],
    )
    .await;
    let as_agent = |agent: &'static str, reason: Option<&'static str>| {
        daemon.host(move |tx| {
            tx.actor = agent;
            control::update_stage(
                tx,
                &v1::UpdateStageRequest {
                    meta: meta(mission(ids::MISSION_LIVE), 0),
                    check_id: "check-waive".into(),
                    evidence_ref: None,
                    waive_reason: reason.map(str::to_owned),
                },
            )
        })
    };
    let reject =
        |result: Result<_, akort_daemon::error::Rejection>| result.expect_err("rejected").code();

    // The reviewer owns the stage but may not waive; a lead outside its lineage may not touch it.
    assert_eq!(
        reject(
            as_agent(ids::AGENT_ROUTE_REPLAY, Some("skip"))
                .await
                .expect("host")
        ),
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        reject(
            as_agent(ids::AGENT_QUALITY, Some("skip"))
                .await
                .expect("host")
        ),
        Some(v1::IssueCode::PermissionDenied)
    );
    assert_eq!(
        reject(
            as_agent(ids::AGENT_MAP_VIEW, Some("   "))
                .await
                .expect("host")
        ),
        Some(v1::IssueCode::InvalidArgument)
    );
    assert!(!check(&daemon, "check-waive").satisfied);

    as_agent(ids::AGENT_MAP_VIEW, Some("covered elsewhere"))
        .await
        .expect("host")
        .expect("ancestor lead waives");
    let waived = check(&daemon, "check-waive");
    assert!(waived.satisfied);
    assert_eq!(waived.verified_by.as_deref(), Some(ids::AGENT_MAP_VIEW));
    let waiver = waived.waiver.expect("waiver");
    assert_eq!(
        (waiver.actor_id.as_str(), waiver.reason.as_str()),
        (ids::AGENT_MAP_VIEW, "covered elsewhere")
    );

    let receipt = update_stage(&daemon, &owner(), "check-waive", None, Some("")).await;
    assert_rejected(&receipt, v1::IssueCode::InvalidArgument);
    assert_accepted(
        &update_stage(
            &daemon,
            &owner(),
            "check-waive",
            None,
            Some("owner override"),
        )
        .await,
    );
    shutdown(daemon);
}

async fn nudge(daemon: &AkortDaemon, agent: &'static str) -> bool {
    daemon
        .host(move |tx| control::nudge_unmet(tx, agent))
        .await
        .expect("host")
        .expect("nudge")
}

fn b_blocked(blockers: &[v1::Blocker]) -> Vec<String> {
    let mut seen: Vec<String> = blockers
        .iter()
        .map(|b| {
            let blocked = b.blocked.as_ref().expect("blocked");
            format!("{}/{}", blocked.kind, blocked.id)
        })
        .collect();
    seen.dedup();
    seen
}

#[tokio::test]
async fn first_incomplete_attempt_commits_the_nudge_and_later_attempts_find_it_spent() {
    let (_dir, daemon) = seeded("stage-nudge");
    let agent = ids::AGENT_MAP_VIEW;
    seed_stage(
        &daemon,
        "stage-nudge",
        ("agents", agent),
        &[("check-n1", "artifact")],
    )
    .await;
    let nudges = |daemon: &AkortDaemon| count(daemon, "SELECT COUNT(*) FROM stage_nudges");
    let wakes = |daemon: &AkortDaemon| inbox_entries(daemon, "stage_nudge:") as i64;

    assert!(
        nudge(&daemon, agent).await,
        "first attempt commits the nudge"
    );
    assert_eq!((nudges(&daemon), wakes(&daemon)), (1, 1));
    assert!(
        !nudge(&daemon, agent).await,
        "same turn: nothing new to write"
    );
    daemon
        .host(move |tx| control::on_turn_end(tx, agent))
        .await
        .expect("host")
        .expect("turn end");
    assert_eq!((nudges(&daemon), wakes(&daemon)), (1, 1));
    assert_eq!(
        daemon.read(|s| control::unmet_required_stages(s, agent)),
        ["stage-nudge"],
        "still unmet, so a completion gate rejects after the committed nudge"
    );

    daemon
        .host(move |tx| {
            tx.internal().agents.get_mut(agent).expect("meta").turn_id = "turn-next".into();
            control::on_turn_end(tx, agent)
        })
        .await
        .expect("host")
        .expect("next turn");
    assert_eq!(
        (nudges(&daemon), wakes(&daemon)),
        (1, 1),
        "an unchanged blocker state never re-nudges on a later turn"
    );

    daemon
        .host(move |tx| {
            let mut changed = tx
                .get::<v1::StageCheck>("check-n1")
                .cloned()
                .expect("check");
            if let Some(r) = changed.r#ref.as_mut() {
                r.revision += 1;
            }
            tx.put(changed);
            tx.internal().agents.get_mut(agent).expect("meta").turn_id = "turn-changed".into();
            control::on_turn_end(tx, agent)
        })
        .await
        .expect("host")
        .expect("changed state");
    assert_eq!(
        (nudges(&daemon), wakes(&daemon)),
        (2, 2),
        "a changed blocker state nudges once more"
    );

    update_stage(&daemon, &owner(), "check-n1", None, Some("not needed")).await;
    daemon
        .host(move |tx| {
            tx.internal().agents.get_mut(agent).expect("meta").turn_id = "turn-after".into();
            Ok(())
        })
        .await
        .expect("host")
        .expect("turn");
    assert!(
        !nudge(&daemon, agent).await,
        "a waived check no longer nudges"
    );
    assert!(
        daemon
            .read(|s| control::unmet_required_stages(s, agent))
            .is_empty()
    );
    shutdown(daemon);
}

fn request(daemon: &AkortDaemon, id: &str) -> v1::OwnerRequest {
    daemon.read(|s| s.get::<v1::OwnerRequest>(id).cloned().expect("request"))
}

fn addressee(request: &v1::OwnerRequest) -> (String, String) {
    let route = request.route_ref.as_ref().expect("route");
    (route.kind.clone(), route.id.clone())
}

fn agent_state(daemon: &AkortDaemon, id: &str) -> Option<v1::AgentState> {
    daemon.read(|s| {
        s.get::<v1::Agent>(id)
            .and_then(|a| a.state)
            .and_then(|raw| v1::AgentState::try_from(raw).ok())
    })
}

async fn as_agent(
    daemon: &AkortDaemon,
    agent: &'static str,
    run: impl FnOnce(&mut akort_daemon::storage::Tx) -> akort_daemon::storage::Decision + Send + 'static,
) -> akort_daemon::storage::Decision {
    daemon
        .host(move |tx| {
            tx.actor = agent;
            run(tx)
        })
        .await
        .expect("host")
}

#[tokio::test]
async fn ask_parent_routes_to_the_parent_and_escalate_walks_up_to_the_owner() {
    let (_dir, daemon) = seeded("ask-escalate");
    let asker = ids::AGENT_MAP_VIEW;
    daemon
        .host(|tx| {
            tx.internal().wave_meta.insert(
                "wave-pending".into(),
                WaveMeta {
                    retired: true,
                    wake_pending: Some(Default::default()),
                    ..Default::default()
                },
            );
            Ok(())
        })
        .await
        .expect("host")
        .expect("pending wake");
    let wave_meta_before = daemon.read(|s| s.internal.wave_meta.clone());

    let asked = as_agent(&daemon, asker, |tx| {
        control::ask_parent(
            tx,
            &v1::AskParentRequest {
                meta: None,
                context_ref: None,
            },
        )
    })
    .await
    .expect("ask");
    let id = asked.result.expect("request ref").id;
    let open = request(&daemon, &id);
    assert_eq!(
        addressee(&open),
        ("agents".into(), ids::AGENT_CLIENT.into())
    );
    assert!(open.blocking && open.resolution.is_none() && open.source_id == asker);
    assert!(matches!(
        open.body,
        Some(v1::owner_request::Body::Escalation(_))
    ));
    assert_eq!(agent_state(&daemon, asker), Some(v1::AgentState::Waiting));
    assert_eq!(
        daemon.read(|s| s.internal.wave_meta.clone()),
        wave_meta_before,
        "ask_parent never touches a pending wave wake"
    );
    let duplicate = as_agent(&daemon, asker, |tx| {
        control::ask_parent(
            tx,
            &v1::AskParentRequest {
                meta: None,
                context_ref: None,
            },
        )
    })
    .await
    .expect_err("one open ask per agent");
    assert_eq!(duplicate.code(), Some(v1::IssueCode::RevisionConflict));

    let escalate = |id: String| v1::EscalateRequest {
        meta: None,
        request_id: id,
    };
    let stranger = as_agent(&daemon, ids::AGENT_QUALITY, {
        let id = id.clone();
        move |tx| control::escalate(tx, &escalate(id))
    })
    .await
    .expect_err("unrelated lead");
    assert_eq!(stranger.code(), Some(v1::IssueCode::PermissionDenied));

    as_agent(&daemon, asker, {
        let id = id.clone();
        move |tx| control::escalate(tx, &escalate(id))
    })
    .await
    .expect("to grandparent");
    assert_eq!(
        addressee(&request(&daemon, &id)),
        ("agents".into(), ids::AGENT_COORDINATOR.into())
    );
    assert_eq!(agent_state(&daemon, asker), Some(v1::AgentState::Waiting));

    as_agent(&daemon, ids::AGENT_COORDINATOR, {
        let id = id.clone();
        move |tx| control::escalate(tx, &escalate(id))
    })
    .await
    .expect("to the owner");
    assert_eq!(addressee(&request(&daemon, &id)).0, "environments");
    assert_eq!(agent_state(&daemon, asker), Some(v1::AgentState::NeedsYou));
    let top = as_agent(&daemon, ids::AGENT_COORDINATOR, {
        let id = id.clone();
        move |tx| control::escalate(tx, &escalate(id))
    })
    .await
    .expect_err("nothing above the owner");
    assert_eq!(top.code(), Some(v1::IssueCode::GateBlocked));

    let root_asks = as_agent(&daemon, ids::AGENT_COORDINATOR, |tx| {
        control::ask_parent(
            tx,
            &v1::AskParentRequest {
                meta: None,
                context_ref: None,
            },
        )
    })
    .await
    .expect("root asks the owner");
    let root_request = request(&daemon, &root_asks.result.expect("ref").id);
    assert_eq!(addressee(&root_request).0, "environments");
    assert_eq!(
        agent_state(&daemon, ids::AGENT_COORDINATOR),
        Some(v1::AgentState::NeedsYou)
    );
    shutdown(daemon);
}

#[tokio::test]
async fn answering_an_ask_parent_resumes_the_waiting_asker() {
    let (_dir, daemon) = seeded("ask-answer");
    let asker = ids::AGENT_MAP_VIEW;
    let asked = as_agent(&daemon, asker, |tx| {
        control::ask_parent(
            tx,
            &v1::AskParentRequest {
                meta: None,
                context_ref: None,
            },
        )
    })
    .await
    .expect("ask");
    let id = asked.result.expect("request ref").id;
    assert_eq!(agent_state(&daemon, asker), Some(v1::AgentState::Waiting));

    let answered = daemon
        .submit(
            &owner(),
            v1::AnswerRequestRequest {
                meta: meta(mission(ids::MISSION_LIVE), 1),
                request_id: id,
                answer: Some(v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::OptionKey("go".into())),
                }),
            },
        )
        .await
        .expect("submit");
    assert_accepted(&answered);
    assert_eq!(agent_state(&daemon, asker), Some(v1::AgentState::Running));
    assert_eq!(
        answer_turns(&daemon),
        1,
        "the asker's next turn is scheduled"
    );
    shutdown(daemon);
}

#[tokio::test]
async fn wave_open_retry_with_the_same_request_id_returns_the_same_wave() {
    let (_dir, daemon) = seeded("wave-open-replay");
    let args = json!({
        "action": "open",
        "parent_id": ids::AGENT_COORDINATOR,
        "expected_count": 2,
        "client_request_id": akort_proto::new_request_id(),
    });
    let waves = |daemon: &AkortDaemon| daemon.read(|s| s.tables.waves.len());
    let before = waves(&daemon);
    let owner = owner();
    let call = || dispatch_builtin_tool(&daemon, &owner, "akort.wave_manage", args.clone());
    let first = call().await.expect("open");
    assert!(!first.is_error, "{}", first.payload);
    let replay = call().await.expect("replayed open");
    assert!(!replay.is_error, "{}", replay.payload);
    assert_eq!(replay.payload["result"], first.payload["result"]);
    assert_eq!(waves(&daemon), before + 1);
    let wave_id = first.payload["result"]["id"].as_str().expect("wave id");
    assert!(
        uuid::Uuid::parse_str(wave_id).is_ok_and(|id| id.get_version_num() == 7),
        "{wave_id}"
    );
    shutdown(daemon);
}

async fn answer_over_mcp(
    daemon: &AkortDaemon,
    actor: &Actor,
    tool: &str,
    args: serde_json::Value,
) -> Result<akort_daemon::mcp::tools::ToolCallResult, akort_daemon::mcp::McpError> {
    dispatch_builtin_tool(daemon, actor, tool, args).await
}

fn answer_args(id: &str) -> serde_json::Value {
    json!({ "action": "answer", "request_id": id, "option_key": "go", "expected_revision": 1 })
}

fn answer_turns(daemon: &AkortDaemon) -> i64 {
    inbox_entries(daemon, "request_answer:") as i64
}

/// System wakes queued for the agents' next turns whose key starts with `prefix`.
fn inbox_entries(daemon: &AkortDaemon, prefix: &str) -> usize {
    daemon.read(|s| {
        s.internal
            .agents
            .values()
            .flat_map(|meta| meta.system_inbox.iter())
            .filter(|wake| wake.key.starts_with(prefix))
            .count()
    })
}

#[tokio::test]
async fn a_parent_answers_a_routed_question_over_mcp_and_the_child_gets_a_turn() {
    let (_dir, daemon) = seeded("parent-answers");
    let asker = agent_actor(&daemon, "tok-asker", ids::AGENT_MAP_VIEW, "lead").await;
    let parent = agent_actor(&daemon, "tok-parent", ids::AGENT_CLIENT, "lead").await;
    let stranger = agent_actor(&daemon, "tok-stranger", ids::AGENT_QUALITY, "lead").await;
    let asked = daemon
        .submit(
            &asker,
            v1::AskParentRequest {
                meta: as_actor(&asker),
                context_ref: None,
            },
        )
        .await
        .expect("ask");
    assert_accepted(&asked);
    let id = asked.result.expect("request ref").id;
    assert!(
        answer_over_mcp(&daemon, &stranger, "akort.escalate", answer_args(&id))
            .await
            .is_err(),
        "only the addressee answers"
    );
    assert_eq!(
        agent_state(&daemon, ids::AGENT_MAP_VIEW),
        Some(v1::AgentState::Waiting)
    );
    assert_eq!(answer_turns(&daemon), 0);

    let answered = answer_over_mcp(&daemon, &parent, "akort.escalate", answer_args(&id))
        .await
        .expect("parent answers");
    assert!(!answered.is_error, "{}", answered.payload);
    assert!(request(&daemon, &id).resolution.is_some());
    assert_eq!(
        agent_state(&daemon, ids::AGENT_MAP_VIEW),
        Some(v1::AgentState::Running)
    );
    assert_eq!(
        answer_turns(&daemon),
        1,
        "the child's continuation turn is scheduled"
    );
    shutdown(daemon);
}

#[tokio::test]
async fn an_implementer_parent_answers_through_ask_parent_and_a_retry_replays() {
    let (_dir, daemon) = seeded("ask-parent-answer");
    daemon
        .host(|tx| {
            for (id, parent, role) in [
                ("agent-impl-parent", ids::AGENT_COORDINATOR, "implementer"),
                ("agent-impl-child", "agent-impl-parent", "researcher"),
            ] {
                tx.internal()
                    .agents
                    .entry(id.into())
                    .or_default()
                    .mission_id = ids::MISSION_LIVE.into();
                tx.put(v1::Agent {
                    r#ref: Some(tx.make_ref("agents", id, 1)),
                    parent_id: Some(parent.into()),
                    thread_id: format!("thread-{id}"),
                    role_key: role.into(),
                    state: Some(v1::AgentState::Running as i32),
                    ..Default::default()
                });
            }
            Ok(())
        })
        .await
        .expect("host")
        .expect("seed agents");
    let child = agent_actor(&daemon, "tok-ichild", "agent-impl-child", "researcher").await;
    let parent = agent_actor(&daemon, "tok-iparent", "agent-impl-parent", "implementer").await;
    let asked = daemon
        .submit(
            &child,
            v1::AskParentRequest {
                meta: as_actor(&child),
                context_ref: None,
            },
        )
        .await
        .expect("ask");
    assert_accepted(&asked);
    let id = asked.result.expect("request ref").id;

    let denied = answer_over_mcp(&daemon, &parent, "akort.escalate", answer_args(&id)).await;
    assert!(denied.is_err(), "an implementer holds no escalate tool");
    let mut args = answer_args(&id);
    args["client_request_id"] = json!(akort_proto::new_request_id());
    let first = answer_over_mcp(&daemon, &parent, "akort.ask_parent", args.clone())
        .await
        .expect("answer through ask_parent");
    assert!(!first.is_error, "{}", first.payload);
    let retry = answer_over_mcp(&daemon, &parent, "akort.ask_parent", args)
        .await
        .expect("a retry with the same client_request_id replays");
    assert_eq!(retry.payload, first.payload);
    assert_eq!(
        answer_turns(&daemon),
        1,
        "answered, and the child resumed, once"
    );
    assert_eq!(
        agent_state(&daemon, "agent-impl-child"),
        Some(v1::AgentState::Running)
    );
    shutdown(daemon);
}

#[tokio::test]
async fn coordinators_may_waive_and_devices_may_not() {
    let (_dir, daemon) = seeded("waiver-roles");
    seed_stage(
        &daemon,
        "stage-roles",
        ("agents", ids::AGENT_ROUTE_REPLAY),
        &[("check-lead", "artifact"), ("check-device", "artifact")],
    )
    .await;
    let lead = agent_actor(&daemon, "tok-waiver", ids::AGENT_CLIENT, "lead").await;
    assert_accepted(&update_stage(&daemon, &lead, "check-lead", None, Some("covered")).await);
    assert!(check(&daemon, "check-lead").waiver.is_some());

    let device = Actor::device("principal-owner", ids::DEVICE_PHONE);
    let denied = daemon
        .submit(
            &device,
            v1::UpdateStageRequest {
                meta: as_actor(&device),
                check_id: "check-device".into(),
                evidence_ref: None,
                waive_reason: Some("phone says so".into()),
            },
        )
        .await
        .expect_err("devices cannot waive");
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);
    assert!(!check(&daemon, "check-device").satisfied);
    shutdown(daemon);
}

#[tokio::test]
async fn stage_ref_selects_the_stage_tree_and_the_completion_gate_commits_one_nudge_then_rejects() {
    let (_dir, daemon) = seeded("stage-ref");
    let agent = ids::AGENT_MAP_VIEW;
    seed_stage(
        &daemon,
        "s-root",
        ("missions", ids::MISSION_LIVE),
        &[("c-root", "artifact")],
    )
    .await;
    seed_stage(
        &daemon,
        "s-child",
        ("missions", ids::MISSION_LIVE),
        &[("c-child", "artifact")],
    )
    .await;
    seed_stage(
        &daemon,
        "s-owned",
        ("agents", agent),
        &[("c-owned", "artifact")],
    )
    .await;
    daemon
        .host(move |tx| {
            let mut child = tx.get::<v1::Stage>("s-child").cloned().expect("child");
            child.parent_stage = Some(tx.make_ref("stages", "s-root", 1));
            tx.put(child);
            let mut row = tx.get::<v1::Agent>(agent).cloned().expect("agent");
            row.stage_ref = Some(tx.make_ref("stages", "s-root", 1));
            tx.put(row);
            Ok(())
        })
        .await
        .expect("host")
        .expect("bind stage_ref");
    assert_eq!(
        daemon.read(|s| control::unmet_required_stages(s, agent)),
        ["s-child", "s-root"],
        "stage_ref wins over ownership"
    );

    let gate = || daemon.host(move |tx| control::completion_gate(tx, agent));
    assert!(
        gate()
            .await
            .expect("host")
            .expect("first attempt is an Ok non-completion")
    );
    let spent = gate()
        .await
        .expect("host")
        .expect_err("later attempts reject");
    assert_eq!(spent.code(), Some(v1::IssueCode::GateBlocked));
    assert_eq!(count(&daemon, "SELECT COUNT(*) FROM stage_nudges"), 2);

    let blockers = || daemon.read(|s| control::stage_blockers(s, "env-local", agent));
    let listed = blockers();
    assert_eq!(
        listed
            .iter()
            .map(|b| b.blocking.as_ref().expect("blocking").id.as_str())
            .collect::<Vec<_>>(),
        ["c-child", "c-root"],
        "one blocker per unmet check of the stage_ref tree, never the owned stage"
    );
    assert!(
        listed
            .iter()
            .all(|b| b.reason_code == control::STAGE_CHECK_UNMET)
    );
    assert_eq!(b_blocked(&listed), [format!("agents/{agent}")]);

    for check_id in ["c-root", "c-child"] {
        update_stage(&daemon, &owner(), check_id, None, Some("done elsewhere")).await;
    }
    assert!(
        blockers().is_empty(),
        "the read gate agrees the checks are met"
    );
    assert!(!gate().await.expect("host").expect("all met"));
    shutdown(daemon);
}

#[tokio::test]
async fn ask_parent_through_the_gateway_authz_reaches_the_decide() {
    let (_dir, daemon) = seeded("ask-e2e");
    let lead = agent_actor(&daemon, "tok-mv", ids::AGENT_MAP_VIEW, "lead").await;
    let receipt = daemon
        .submit(
            &lead,
            v1::AskParentRequest {
                meta: as_actor(&lead),
                context_ref: None,
            },
        )
        .await
        .expect("submit");
    assert_accepted(&receipt);
    shutdown(daemon);
}

async fn set_permissions(
    daemon: &AkortDaemon,
    scope: v1::PermissionScope,
    mode: v1::RuntimeMode,
    target: v1::Target,
) -> v1::Receipt {
    daemon
        .submit(
            &owner(),
            v1::SetPermissionsRequest {
                meta: meta(target, 0),
                scope: Some(scope as i32),
                mode: Some(mode as i32),
            },
        )
        .await
        .expect("submit")
}

fn mode(daemon: &AkortDaemon, agent: &str) -> Option<v1::RuntimeMode> {
    daemon.read(|s| control::effective_runtime_mode(s, agent))
}

#[tokio::test]
async fn set_permissions_subtree_applies_to_descendants_only() {
    use v1::PermissionScope::{Agent, Mission, Subtree};
    use v1::RuntimeMode::{ApprovalRequired, FullAccess};
    let (_dir, daemon) = seeded("permissions");
    let (client, map_view, route_replay, quality) = (
        ids::AGENT_CLIENT,
        ids::AGENT_MAP_VIEW,
        ids::AGENT_ROUTE_REPLAY,
        ids::AGENT_QUALITY,
    );
    for agent in [client, map_view, route_replay, quality] {
        assert_eq!(mode(&daemon, agent), None, "{agent} is unset by default");
    }

    assert_accepted(&set_permissions(&daemon, Subtree, FullAccess, entity(client)).await);
    for agent in [client, map_view, route_replay] {
        assert_eq!(
            mode(&daemon, agent),
            Some(FullAccess),
            "{agent} inherits the subtree"
        );
    }
    assert_eq!(
        mode(&daemon, quality),
        None,
        "siblings are outside the subtree"
    );

    assert_accepted(&set_permissions(&daemon, Agent, ApprovalRequired, entity(map_view)).await);
    assert_eq!(
        mode(&daemon, map_view),
        Some(ApprovalRequired),
        "own AGENT override wins"
    );
    assert_eq!(
        mode(&daemon, route_replay),
        Some(FullAccess),
        "an AGENT override does not propagate to descendants"
    );

    assert_accepted(
        &set_permissions(&daemon, Mission, FullAccess, mission(ids::MISSION_LIVE)).await,
    );
    assert_eq!(mode(&daemon, quality), Some(FullAccess), "mission default");
    assert_eq!(
        mode(&daemon, map_view),
        Some(ApprovalRequired),
        "agent override beats mission"
    );
    assert_rejected(
        &set_permissions(&daemon, Agent, FullAccess, entity("agent-missing")).await,
        v1::IssueCode::NotFound,
    );

    let lead = agent_actor(&daemon, "tok-lead-perm", client, "lead").await;
    let denied = daemon
        .submit(
            &lead,
            v1::SetPermissionsRequest {
                meta: as_actor(&lead),
                scope: Some(Agent as i32),
                mode: Some(FullAccess as i32),
            },
        )
        .await
        .expect_err("agents cannot raise their own mode");
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);
    shutdown(daemon);
}

/// True when the external-tool call by `agent` stops at the runtime approval gate.
async fn gated_by_runtime_mode(daemon: &Arc<AkortDaemon>, token: &str, agent: &str) -> bool {
    let pool = akort_daemon::mcp::ExternalMcpPool::new();
    let spec = ExternalMcpServerSpec::new(
        "srv",
        ExternalMcpTransport::StreamableHttp {
            url: "http://127.0.0.1:1/srv".into(),
            headers: Default::default(),
        },
        "cred",
        "ws",
    )
    .with_allowed_roles(["lead"]);
    let actor = agent_actor(daemon, token, agent, "lead").await;
    let error = pool
        .call_tool_with_spec(daemon, &actor, &spec, "ext__srv__echo", json!({}))
        .await
        .expect_err("no live server behind the spec");
    matches!(error, akort_daemon::mcp::McpError::GateBlocked(ref m) if m.contains("APPROVAL_KIND_TOOL"))
}

#[tokio::test]
async fn unset_runtime_mode_keeps_external_tools_open() {
    let (_dir, daemon) = seeded("gate-unset");
    assert!(!gated_by_runtime_mode(&daemon, "tok-unset", ids::AGENT_QUALITY).await);
    shutdown(daemon);
}

#[tokio::test]
async fn explicit_approval_required_blocks_external_tools_at_mission_and_subtree_scope() {
    use v1::PermissionScope::{Mission, Subtree};
    use v1::RuntimeMode::ApprovalRequired;
    let (_dir, daemon) = seeded("gate-explicit");
    assert_accepted(
        &set_permissions(
            &daemon,
            Subtree,
            ApprovalRequired,
            entity(ids::AGENT_CLIENT),
        )
        .await,
    );
    assert!(gated_by_runtime_mode(&daemon, "tok-sub", ids::AGENT_MAP_VIEW).await);
    assert!(!gated_by_runtime_mode(&daemon, "tok-out", ids::AGENT_QUALITY).await);
    assert_accepted(
        &set_permissions(
            &daemon,
            Mission,
            ApprovalRequired,
            mission(ids::MISSION_LIVE),
        )
        .await,
    );
    assert!(gated_by_runtime_mode(&daemon, "tok-mission", ids::AGENT_QUALITY).await);
    shutdown(daemon);
}

#[tokio::test]
async fn explicit_agent_full_access_overrides_a_mission_approval_requirement() {
    use v1::PermissionScope::{Agent, Mission};
    use v1::RuntimeMode::{ApprovalRequired, FullAccess};
    let (_dir, daemon) = seeded("gate-override");
    assert_accepted(
        &set_permissions(
            &daemon,
            Mission,
            ApprovalRequired,
            mission(ids::MISSION_LIVE),
        )
        .await,
    );
    assert_accepted(&set_permissions(&daemon, Agent, FullAccess, entity(ids::AGENT_QUALITY)).await);
    assert!(!gated_by_runtime_mode(&daemon, "tok-free", ids::AGENT_QUALITY).await);
    assert!(gated_by_runtime_mode(&daemon, "tok-held", ids::AGENT_MAP_VIEW).await);
    shutdown(daemon);
}

#[tokio::test]
async fn mcp_watcher_notify_passes_the_actor_and_a_stale_generation_is_stale_turn() {
    let (_dir, daemon) = seeded("mcp-notify");
    let enable = daemon
        .submit(
            &owner(),
            v1::SetWatcherRequest {
                meta: meta(
                    v1::Target {
                        mission_id: Some(ids::MISSION_LIVE.into()),
                        ..entity(ids::WATCHER_PRS)
                    },
                    0,
                ),
                rule_ref: None,
                action: Some(v1::WatcherAction::Enable as i32),
            },
        )
        .await
        .expect("enable");
    assert_accepted(&enable);
    run_due(&daemon, akort_daemon::fixture::at(11, 0))
        .await
        .expect("run due");
    let trigger: String = rusqlite::Connection::open_with_flags(
        daemon.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("ledger")
    .query_row("SELECT trigger_key FROM watcher_runs LIMIT 1", [], |row| {
        row.get(0)
    })
    .expect("trigger");
    let watcher = agent_actor(&daemon, "tok-watch", ids::AGENT_PR_WATCH, "watcher").await;
    let notify = |generation: u64| {
        dispatch_builtin_tool(
            &daemon,
            &watcher,
            "akort.watcher_notify",
            json!({
                "watcher_id": ids::WATCHER_PRS,
                "watcher_generation": generation,
                "trigger_key": trigger,
            }),
        )
    };

    let stale = notify(99).await.expect("rejection is a tool result");
    assert!(stale.is_error);
    assert_eq!(
        stale.payload["issue"]["code"], "ISSUE_CODE_STALE_TURN",
        "{}",
        stale.payload
    );
    let fresh = notify(1).await.expect("notify");
    assert!(!fresh.is_error, "{}", fresh.payload);
    assert_eq!(fresh.payload["phase"], "completed");
    shutdown(daemon);
}
