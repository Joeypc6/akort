//! Watcher cursors, due-run claims and parent notification (D-12 runner on the maintenance tick).

use akort_proto::v1;
use akort_proto::v1::{AgentState, IssueCode};
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use sha2::Digest;
use tonic::Status;

use super::waves::enqueue_system_wake;
use super::{bump, mission_of_agent};
use crate::clock::ts;
use crate::daemon::AkortDaemon;
use crate::error::{Rejection, issue, not_found};
use crate::state::{DaemonState, agent_state, ref_id};
use crate::storage::{Accepted, Decision, Tx};

const DEFAULT_INTERVAL_MS: i64 = 30 * 60 * 1000;
const WATCHER_TIMEOUT_MS: i64 = 30 * 60 * 1000;
const MAX_QUIET_BACKOFF_SHIFT: i64 = 3;

/// The watcher-agent wake for one run; recovery derives the same key from `run_id`.
pub fn run_intent_key(run_id: &str) -> String {
    format!("watcher_run:{run_id}")
}

/// The parent wake for one notified run.
pub fn notify_intent_key(run_id: &str) -> String {
    format!("watcher_notify:{run_id}")
}

fn sql_err(_: rusqlite::Error) -> Rejection {
    issue(IssueCode::Unsupported)
}

fn cursor_generation(tx: &Tx, watcher_id: &str) -> Result<Option<u64>, Rejection> {
    tx.sql
        .query_row(
            "SELECT generation FROM watcher_cursors WHERE watcher_id = ?1",
            [watcher_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map(|g| g.map(|g| g as u64))
        .map_err(sql_err)
}

/// `NotifyWatcherParent`: `woken` → `notified`; tombstoned or stale generations are `STALE_TURN`.
pub fn notify_watcher_parent(tx: &mut Tx, request: &v1::NotifyWatcherParentRequest) -> Decision {
    let watcher_id = request.watcher_id.as_str();
    let (root_id, live) = match tx.get::<v1::Watcher>(watcher_id) {
        Some(watcher) => (watcher.root_id.clone(), true),
        None => match tx.internal_ref().removed_watcher_targets.get(watcher_id) {
            Some(tomb) => (tomb.root_id.clone(), false),
            None => return Err(not_found()),
        },
    };
    if tx.actor != root_id {
        return Err(issue(IssueCode::PermissionDenied));
    }
    if !live || cursor_generation(tx, watcher_id)? != Some(request.watcher_generation) {
        return Err(issue(IssueCode::StaleTurn));
    }
    let run: Option<(String, String, Option<String>)> = tx
        .sql
        .query_row(
            "SELECT run_id, state, notification_idempotency_key FROM watcher_runs
             WHERE watcher_id = ?1 AND watcher_generation = ?2 AND trigger_key = ?3",
            params![
                watcher_id,
                request.watcher_generation as i64,
                request.trigger_key
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sql_err)?;
    let Some((run_id, state, key)) = run else {
        return Err(not_found());
    };
    match state.as_str() {
        "notified" if key.as_deref() == Some(request.notification_idempotency_key.as_str()) => {
            let run_ref = tx
                .get::<v1::WatcherRun>(&run_id)
                .and_then(|run| run.r#ref.clone());
            return Ok(Accepted::completed(request.watcher_generation, run_ref));
        }
        "notified" => return Err(issue(IssueCode::IdempotencyConflict)),
        "woken" => {}
        _ => return Err(issue(IssueCode::StaleTurn)),
    }
    tx.sql
        .execute(
            "UPDATE watcher_runs SET state = 'notified', outcome = 'notified',
               notification_idempotency_key = ?2, finished_at = ?3 WHERE run_id = ?1",
            params![
                run_id,
                request.notification_idempotency_key,
                tx.now.to_rfc3339()
            ],
        )
        .map_err(sql_err)?;
    let parent = tx
        .get::<v1::Agent>(&root_id)
        .and_then(|agent| agent.parent_id.clone())
        .filter(|id| !id.is_empty());
    if let Some(parent) = parent {
        let text = format!(
            "Watcher {watcher_id} reports on trigger {}.{}",
            request.trigger_key,
            request
                .result_ref
                .as_ref()
                .map(|r| format!(" Result: {} {}.", r.kind, r.id))
                .unwrap_or_default()
        );
        enqueue_system_wake(
            tx,
            &parent,
            &notify_intent_key(&run_id),
            text,
            request.result_ref.clone(),
        )?;
    }
    let run_ref = settle_run_row(
        tx,
        &run_id,
        v1::WatcherRunOutcome::Notified,
        request.result_ref.clone(),
    );
    Ok(Accepted::completed(request.watcher_generation, run_ref))
}

/// Updates the `WatcherRun` read projection; returns its ref.
fn settle_run_row(
    tx: &mut Tx,
    run_id: &str,
    outcome: v1::WatcherRunOutcome,
    result_ref: Option<v1::Ref>,
) -> Option<v1::Ref> {
    let mut run = tx.get::<v1::WatcherRun>(run_id).cloned()?;
    run.outcome = Some(outcome as i32);
    if outcome != v1::WatcherRunOutcome::Running {
        run.finished_at = Some(ts(tx.now));
    }
    if result_ref.is_some() {
        run.result_ref = result_ref;
    }
    bump(&mut run.r#ref);
    let r = run.r#ref.clone();
    tx.put(run);
    r
}

/// `set_watcher` hook: ENABLE upserts the cursor; DISABLE/REMOVE bump its generation.
pub fn on_set_watcher(
    tx: &mut Tx,
    watcher_id: &str,
    action: v1::WatcherAction,
) -> Result<(), Rejection> {
    let rule_id = tx
        .get::<v1::Watcher>(watcher_id)
        .map(|w| ref_id(&w.rule_ref))
        .or_else(|| {
            tx.internal_ref()
                .removed_watcher_targets
                .get(watcher_id)
                .map(|t| t.rule_id.clone())
        })
        .unwrap_or_default();
    let spec = serde_json::json!({ "rule_id": rule_id, "interval_ms": DEFAULT_INTERVAL_MS });
    tx.sql
        .execute(
            "INSERT INTO watcher_cursors (watcher_id, trigger_spec_json, generation) VALUES (?1, ?2, 1)
             ON CONFLICT (watcher_id) DO NOTHING",
            params![watcher_id, spec.to_string()],
        )
        .map_err(sql_err)?;
    if action == v1::WatcherAction::Enable {
        tx.sql
            .execute(
                "UPDATE watcher_cursors SET next_run_ms = NULL, consecutive_quiet = 0 WHERE watcher_id = ?1",
                [watcher_id],
            )
            .map_err(sql_err)?;
    } else {
        tx.sql
            .execute(
                "UPDATE watcher_cursors SET generation = generation + 1 WHERE watcher_id = ?1",
                [watcher_id],
            )
            .map_err(sql_err)?;
    }
    let generation = cursor_generation(tx, watcher_id)?.unwrap_or(1);
    if action == v1::WatcherAction::Remove {
        let internal = tx.internal();
        let mission_id = internal
            .removed_watcher_missions
            .get(watcher_id)
            .cloned()
            .unwrap_or_default();
        if let Some(tomb) = internal.removed_watcher_targets.get_mut(watcher_id) {
            tomb.generation = generation;
            tomb.mission_id = mission_id;
        }
    } else if let Some(mut watcher) = tx.get::<v1::Watcher>(watcher_id).cloned()
        && watcher.generation != generation
    {
        watcher.generation = generation;
        tx.put(watcher);
    }
    Ok(())
}

struct DueCursor {
    watcher_id: String,
    spec: String,
    policy: String,
    generation: u64,
    last_fingerprint: Option<String>,
    next_run_ms: Option<i64>,
    consecutive_quiet: i64,
}

/// The slot a due cursor runs now (if any) and its next due time, per catch-up policy.
fn plan_trigger(
    next_run_ms: Option<i64>,
    interval_ms: i64,
    consecutive_quiet: i64,
    policy: &str,
    now_ms: i64,
) -> (Option<i64>, i64) {
    let step = interval_ms.max(1) << consecutive_quiet.clamp(0, MAX_QUIET_BACKOFF_SHIFT);
    let Some(due) = next_run_ms else {
        return (Some(now_ms), now_ms + step);
    };
    let missed = (now_ms - due) / interval_ms.max(1);
    match policy {
        "skip" if missed > 0 => (None, due + (missed + 1) * interval_ms.max(1)),
        "run_once" => (Some(due), due + interval_ms.max(1)),
        _ => {
            let slot = due + missed * interval_ms.max(1);
            (Some(slot), slot + step)
        }
    }
}

/// Activity fingerprint of the watcher's mission: plan nodes and their findings, never agents.
fn fingerprint(state: &DaemonState, watcher_id: &str, spec: &str) -> Option<String> {
    let watcher = state.get::<v1::Watcher>(watcher_id).filter(|w| w.enabled)?;
    let mission_id = mission_of_agent(state, &watcher.root_id)?;
    let mut hasher = sha2::Sha256::new();
    hasher.update(spec.as_bytes());
    for (node_id, meta) in &state.internal.nodes {
        if meta.mission_id != mission_id {
            continue;
        }
        if let Some(node) = state.get::<v1::PlanNode>(node_id) {
            hasher.update(format!("n:{node_id}:{};", node.revision).as_bytes());
        }
    }
    for (id, finding) in state.rows::<v1::Finding>() {
        let in_mission = state
            .internal
            .nodes
            .get(&finding.lane_id)
            .is_some_and(|meta| meta.mission_id == mission_id);
        if in_mission {
            let rev = finding.r#ref.as_ref().map_or(0, |r| r.revision);
            hasher.update(format!("f:{id}:{rev};").as_bytes());
        }
    }
    Some(hex::encode(hasher.finalize()))
}

fn interval_of(spec: &str) -> i64 {
    serde_json::from_str::<serde_json::Value>(spec)
        .ok()
        .and_then(|v| v.get("interval_ms").and_then(serde_json::Value::as_i64))
        .filter(|ms| *ms > 0)
        .unwrap_or(DEFAULT_INTERVAL_MS)
}

/// Expires `woken` runs whose wake settled or whose agent stopped without a notify.
pub async fn recover_stranded(daemon: &AkortDaemon, now: DateTime<Utc>) -> Result<(), Status> {
    let recovered = daemon.host(move |tx| expire_stranded(tx, now)).await?;
    recovered.map_err(crate::error::issue_status)
}

fn expire_stranded(tx: &mut Tx, now: DateTime<Utc>) -> Result<(), Rejection> {
    let rows: Vec<(String, String, i64, String, String)> = {
        let mut stmt = tx
            .sql
            .prepare(
                "SELECT run_id, watcher_id, watcher_generation, state, started_at FROM watcher_runs
                 WHERE state IN ('claimed', 'woken')",
            )
            .map_err(sql_err)?;
        stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map_err(sql_err)?
    };
    let now_ms = now.timestamp_millis();
    for (run_id, watcher_id, generation, state, started_at) in rows {
        if state == "woken" {
            let started_ms =
                DateTime::parse_from_rfc3339(&started_at).map_or(0, |t| t.timestamp_millis());
            if now_ms - started_ms < WATCHER_TIMEOUT_MS {
                continue;
            }
            let key = run_intent_key(&run_id);
            let outbox: Option<String> = tx
                .sql
                .query_row(
                    "SELECT state FROM outbox WHERE intent_key = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_err)?;
            let effect_over = outbox.as_deref().is_none_or(|s| s == "done")
                || tx
                    .internal_ref()
                    .uncertain_outbox_intents
                    .contains_key(&key);
            let agent_gone = tx
                .get::<v1::Watcher>(&watcher_id)
                .and_then(|w| tx.get::<v1::Agent>(&w.root_id))
                .is_none_or(|agent| {
                    matches!(
                        agent_state(agent),
                        Some(AgentState::Stopped | AgentState::Failed)
                    )
                });
            if !effect_over && !agent_gone {
                continue;
            }
        }
        tx.sql
            .execute(
                "UPDATE watcher_runs SET state = 'expired', outcome = 'expired', finished_at = ?2
                 WHERE run_id = ?1",
                params![run_id, now.to_rfc3339()],
            )
            .map_err(sql_err)?;
        tx.sql
            .execute(
                "UPDATE watcher_cursors SET last_fingerprint = NULL,
                   next_run_ms = CASE catchup_policy WHEN 'skip' THEN ?3 + json_extract(trigger_spec_json, '$.interval_ms') ELSE ?3 END
                 WHERE watcher_id = ?1 AND generation = ?2",
                params![watcher_id, generation, now_ms],
            )
            .map_err(sql_err)?;
        settle_run_row(tx, &run_id, v1::WatcherRunOutcome::Failed, None);
    }
    Ok(())
}

/// Claims due watcher runs and enqueues their wakes, one writer tx per trigger.
pub async fn run_due(daemon: &AkortDaemon, now: DateTime<Utc>) -> Result<(), Status> {
    let now_ms = now.timestamp_millis();
    let cursors = daemon
        .query_ledger(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT watcher_id, trigger_spec_json, catchup_policy, generation, last_fingerprint,
                        next_run_ms, consecutive_quiet
                 FROM watcher_cursors WHERE next_run_ms IS NULL OR next_run_ms <= ?1",
            )?;
            let rows = stmt
                .query_map([now_ms], |row| {
                    Ok(DueCursor {
                        watcher_id: row.get(0)?,
                        spec: row.get(1)?,
                        policy: row.get(2)?,
                        generation: row.get::<_, i64>(3)? as u64,
                        last_fingerprint: row.get(4)?,
                        next_run_ms: row.get(5)?,
                        consecutive_quiet: row.get(6)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    for cursor in cursors {
        let Some(fp) = daemon.read(|s| fingerprint(s, &cursor.watcher_id, &cursor.spec)) else {
            continue;
        };
        // A lost claim race or a generation change rolls back this trigger only.
        let _ = daemon
            .host(move |tx| run_trigger(tx, &cursor, &fp, now))
            .await?;
    }
    Ok(())
}

fn run_trigger(
    tx: &mut Tx,
    cursor: &DueCursor,
    fingerprint: &str,
    now: DateTime<Utc>,
) -> Result<(), Rejection> {
    let watcher_id = cursor.watcher_id.as_str();
    let watcher = tx
        .get::<v1::Watcher>(watcher_id)
        .filter(|w| w.enabled)
        .cloned()
        .ok_or_else(|| issue(IssueCode::StaleTurn))?;
    if cursor_generation(tx, watcher_id)? != Some(cursor.generation) {
        return Err(issue(IssueCode::StaleTurn));
    }
    let now_ms = now.timestamp_millis();
    let (slot, next_run_ms) = plan_trigger(
        cursor.next_run_ms,
        interval_of(&cursor.spec),
        cursor.consecutive_quiet,
        &cursor.policy,
        now_ms,
    );
    let Some(slot) = slot else {
        tx.sql
            .execute(
                "UPDATE watcher_cursors SET next_run_ms = ?2 WHERE watcher_id = ?1",
                params![watcher_id, next_run_ms],
            )
            .map_err(sql_err)?;
        return Ok(());
    };
    let trigger_key = format!("slot:{slot}");
    let run_id = uuid::Uuid::now_v7().to_string();
    let claimed = tx
        .sql
        .execute(
            "INSERT INTO watcher_runs (run_id, watcher_id, watcher_generation, trigger_key, state, started_at)
             VALUES (?1, ?2, ?3, ?4, 'claimed', ?5)
             ON CONFLICT (watcher_id, watcher_generation, trigger_key) DO NOTHING",
            params![
                run_id,
                watcher_id,
                cursor.generation as i64,
                trigger_key,
                now.to_rfc3339()
            ],
        )
        .map_err(sql_err)?;
    if claimed == 0 {
        return Err(issue(IssueCode::IdempotencyConflict));
    }
    let quiet = cursor.last_fingerprint.as_deref() == Some(fingerprint);
    let outcome = if quiet {
        tx.sql
            .execute(
                "UPDATE watcher_cursors SET consecutive_quiet = consecutive_quiet + 1, next_run_ms = ?2
                 WHERE watcher_id = ?1",
                params![watcher_id, next_run_ms],
            )
            .map_err(sql_err)?;
        "quiet"
    } else {
        let text = format!(
            "Watcher {watcher_id} trigger {trigger_key} (generation {}): state changed; check and notify your parent if needed.",
            cursor.generation
        );
        enqueue_system_wake(tx, &watcher.root_id, &run_intent_key(&run_id), text, None)?;
        tx.sql
            .execute(
                "UPDATE watcher_cursors SET consecutive_quiet = 0, last_fingerprint = ?2, next_run_ms = ?3
                 WHERE watcher_id = ?1",
                params![watcher_id, fingerprint, next_run_ms],
            )
            .map_err(sql_err)?;
        "woken"
    };
    tx.sql
        .execute(
            "UPDATE watcher_runs SET state = ?2, outcome = ?2,
               finished_at = CASE ?2 WHEN 'quiet' THEN ?3 ELSE NULL END WHERE run_id = ?1",
            params![run_id, outcome, now.to_rfc3339()],
        )
        .map_err(sql_err)?;
    let run_outcome = if quiet {
        v1::WatcherRunOutcome::Quiet
    } else {
        v1::WatcherRunOutcome::Running
    };
    tx.put(v1::WatcherRun {
        r#ref: Some(tx.make_ref("watcher_runs", &run_id, 1)),
        watcher_id: watcher_id.to_owned(),
        started_at: Some(ts(now)),
        finished_at: quiet.then(|| ts(now)),
        outcome: Some(run_outcome as i32),
        result_ref: None,
        watcher_generation: cursor.generation,
        trigger_key,
    });
    let mut watcher = watcher;
    watcher.last_run_at = Some(ts(now));
    tx.put(watcher);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::plan_trigger;

    const H: i64 = 3_600_000;

    #[test]
    fn catchup_policies_pick_slots() {
        assert_eq!(
            plan_trigger(None, H, 0, "coalesce_one", 10),
            (Some(10), 10 + H)
        );
        assert_eq!(
            plan_trigger(Some(0), H, 0, "coalesce_one", 3 * H + 5),
            (Some(3 * H), 4 * H)
        );
        assert_eq!(
            plan_trigger(Some(0), H, 0, "run_once", 3 * H + 5),
            (Some(0), H)
        );
        assert_eq!(
            plan_trigger(Some(0), H, 0, "skip", 3 * H + 5),
            (None, 4 * H)
        );
        assert_eq!(plan_trigger(Some(0), H, 0, "skip", 5), (Some(0), H));
        assert_eq!(
            plan_trigger(Some(0), H, 2, "coalesce_one", 5),
            (Some(0), 4 * H)
        );
    }
}
