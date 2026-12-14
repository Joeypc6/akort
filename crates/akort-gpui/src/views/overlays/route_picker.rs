use std::time::{Duration, SystemTime, UNIX_EPOCH};

use akort_client::StoreSnapshot;
use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, Entity, EntityId,
    Focusable as _, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, div, px,
};

use crate::components;
use crate::layout::{LayoutMode, LayoutRects, Rect};
use crate::perf::ease_out_quint;
use crate::session::{
    DesktopSession, HandoffContextMode, HandoffTiming, ManagementView, RoutingTab, StagedHandoff,
    default_context_mode, resolve_agent_route_view,
};
use crate::text_input::{TextInput, TextInputConfig, TextInputEvent, input_for};
use crate::theme::{self, AgentState};
use crate::v1;
use crate::views::placed;

use super::{
    AutoFocusSlot, OverlayUiStore, ROUTE_PICKER_H, ROUTE_PICKER_W, auto_focus_hook, footer_hint,
    overlay_keycap, route_picker_rect, top_highlight_seam,
};

pub(super) const ROUTE_PICKER_INPUT_KEY: &str = "route-picker-search";

pub(super) struct RoutePickerState {
    pub(super) was_open: bool,
    pub(super) pending_focus: bool,
    pub(super) search_query: String,
    pub(super) selected_index: usize,
    pub(super) timing: HandoffTiming,
    pub(super) context_mode: HandoffContextMode,
    pub(super) open_gen: u64,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) sub: Option<(EntityId, Subscription)>,
}

impl Default for RoutePickerState {
    fn default() -> Self {
        Self {
            was_open: false,
            pending_focus: false,
            search_query: String::new(),
            selected_index: 0,
            timing: HandoffTiming::default(),
            context_mode: HandoffContextMode::default(),
            open_gen: 0,
            scroll_handle: ScrollHandle::new(),
            sub: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RouteCandidate {
    pub(super) id: String,
    pub(super) harness_key: String,
    pub(super) harness_label: String,
    pub(super) model_key: String,
    pub(super) model_label: String,
    pub(super) account_key: String,
    pub(super) account_label: String,
    pub(super) pool_key: String,
    pub(super) environment_id: String,
    pub(super) execution_mode: v1::RouteExecutionMode,
    pub(super) quota_remaining_pct: Option<u8>,
    pub(super) quota_label: String,
    pub(super) env_badge: Option<String>,
    pub(super) health_color: theme::Token,
    pub(super) selectable: bool,
    pub(super) is_current: bool,
}

impl RouteCandidate {
    pub(super) fn display_label(&self) -> String {
        if self.account_label.is_empty() {
            self.model_label.clone()
        } else {
            format!("{} · {}", self.model_label, self.account_label)
        }
    }

    pub(super) fn to_route_target(&self) -> v1::RouteTarget {
        v1::RouteTarget {
            environment_id: self.environment_id.clone(),
            harness_key: self.harness_key.clone(),
            model_key: self.model_key.clone(),
            pool_key: self.pool_key.clone(),
            effort_key: None,
            execution_mode: Some(self.execution_mode as i32),
        }
    }
}

pub(super) fn format_quota_window(
    quota: &v1::QuotaWindow,
    _account_measured_secs: Option<i64>,
) -> (u8, String) {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    format_quota_window_at(quota, now_secs)
}

pub(super) fn format_quota_window_at(quota: &v1::QuotaWindow, now_secs: i64) -> (u8, String) {
    let remaining_pct = ((1.0 - quota.used_fraction).clamp(0.0, 1.0) * 100.0).round() as u8;
    let reset_text = quota.resets_at.as_ref().map(|reset| {
        if reset.seconds > now_secs {
            let delta = reset.seconds - now_secs;
            if delta >= 3600 {
                format!("resets {}h {:02}m", delta / 3600, (delta % 3600) / 60)
            } else if delta >= 60 {
                format!("resets {}m", delta / 60)
            } else {
                "resets <1m".to_owned()
            }
        } else {
            chrono::DateTime::from_timestamp(reset.seconds, reset.nanos.max(0) as u32).map_or_else(
                || "reset due".to_owned(),
                |dt| format!("resets {}", dt.format("%H:%M UTC")),
            )
        }
    });
    let label = match reset_text {
        Some(reset) => format!("{remaining_pct}% left · {reset}"),
        None => format!("{remaining_pct}% left"),
    };
    (remaining_pct, label)
}

pub(super) fn clamped_route_picker_rect(layout: &LayoutRects) -> Rect {
    let window = layout.window;
    if layout.mode != LayoutMode::Portrait
        && layout.management_list.is_none()
        && layout.coordinator.w >= 360.0
    {
        let coord = layout.coordinator;
        let max_w = (coord.w - 32.0).max(320.0);
        let w = ROUTE_PICKER_W.min(max_w).min((window.w - 32.0).max(320.0));
        let h = ROUTE_PICKER_H.min((window.h - 96.0).max(280.0));
        let x = (coord.x + 12.0)
            .max(16.0)
            .min((coord.right() - w - 12.0).max(16.0))
            .min((window.w - w - 16.0).max(16.0));
        let y = (layout.composer.y - h - 8.0)
            .max(layout.chrome.bottom() + 12.0)
            .min((window.h - h - 16.0).max(12.0));
        return Rect::new(x.round(), y.round(), w.round(), h.round());
    }
    route_picker_rect(layout)
}

pub(super) fn route_list_child_index(
    candidates: &[RouteCandidate],
    selected_idx: usize,
) -> Option<usize> {
    if selected_idx >= candidates.len() {
        return None;
    }
    let mut child_ix = 0usize;
    let mut last_harness = "";
    for (idx, candidate) in candidates.iter().enumerate() {
        if candidate.harness_key != last_harness {
            child_ix += 1;
            last_harness = candidate.harness_key.as_str();
        }
        if idx == selected_idx {
            return Some(child_ix);
        }
        child_ix += 1;
    }
    None
}

fn account_status_health(account: &v1::Account) -> (theme::Token, Option<&'static str>, bool) {
    let status = account
        .status
        .and_then(|s| v1::AccountLifecycleStatus::try_from(s).ok());
    let health = account
        .health
        .and_then(|h| v1::AccountHealth::try_from(h).ok());
    match (status, health) {
        (Some(v1::AccountLifecycleStatus::AccountStatusDisabled), _) => {
            (AgentState::Failed.color(), Some("Disabled"), false)
        }
        (Some(v1::AccountLifecycleStatus::AccountStatusDisconnected), _) => {
            (AgentState::Failed.color(), Some("Disconnected"), false)
        }
        (_, Some(v1::AccountHealth::Unhealthy)) => {
            (AgentState::Failed.color(), Some("Unhealthy"), false)
        }
        (Some(v1::AccountLifecycleStatus::AccountStatusCooldown), _) => {
            (AgentState::NeedsYou.color(), Some("Cooldown"), false)
        }
        (Some(v1::AccountLifecycleStatus::AccountStatusDraining), _) => {
            (AgentState::NeedsYou.color(), Some("Draining"), true)
        }
        (_, Some(v1::AccountHealth::Degraded)) => {
            (AgentState::NeedsYou.color(), Some("Degraded"), true)
        }
        (
            Some(v1::AccountLifecycleStatus::AccountStatusActive),
            Some(v1::AccountHealth::Healthy),
        ) => (AgentState::Running.color(), None, true),
        (Some(v1::AccountLifecycleStatus::AccountStatusActive), _) => {
            (AgentState::Running.color(), None, true)
        }
        _ => (theme::TERTIARY, None, true),
    }
}

pub(super) fn build_route_candidates(
    snapshot: &StoreSnapshot,
    target_agent_id: Option<&str>,
    query: &str,
) -> Vec<RouteCandidate> {
    let current = target_agent_id.map(|id| resolve_agent_route_view(snapshot, id));
    let agent_exec_env = target_agent_id
        .and_then(|id| snapshot.agents.get(id))
        .map(|a| a.execution_environment_id.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(snapshot.environment_id.as_str());

    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();

    let mut harnesses: Vec<&v1::Harness> = snapshot
        .harnesses
        .values()
        .filter(|h| h.connection == Some(v1::HarnessConnection::Connected as i32))
        .collect();
    harnesses.sort_by(|a, b| {
        a.label
            .cmp(&b.label)
            .then_with(|| a.harness_key.cmp(&b.harness_key))
    });

    let mut out = Vec::new();
    for harness in harnesses {
        let h_key = harness.harness_key.as_str();
        let h_label = if harness.label.is_empty() {
            h_key
        } else {
            harness.label.as_str()
        };

        let mut models: Vec<&v1::Model> = snapshot
            .models
            .values()
            .filter(|m| m.harness_key == h_key)
            .collect();
        models.sort_by(|a, b| {
            a.label
                .cmp(&b.label)
                .then_with(|| a.model_key.cmp(&b.model_key))
        });
        if models.is_empty() {
            continue;
        }

        let pool = snapshot.pools.values().find(|p| p.harness_key == h_key);
        let pool_key = pool.map_or("", |p| p.pool_key.as_str());
        let pool_label = pool.map_or("", |p| p.label.as_str());

        let mut accounts: Vec<(&str, &v1::Account, Option<&v1::QuotaWindow>)> = snapshot
            .accounts
            .iter()
            .filter(|(_, acc)| acc.harness_key == h_key)
            .map(|(acc_id, acc)| {
                let worst_quota = snapshot
                    .quotas
                    .values()
                    .filter(|q| q.account_key == *acc_id)
                    .max_by(|a, b| a.used_fraction.total_cmp(&b.used_fraction));
                (acc_id.as_str(), acc, worst_quota)
            })
            .collect();
        accounts.sort_by(|(a_id, a, aq), (b_id, b, bq)| {
            let a_active = a.status == Some(v1::AccountLifecycleStatus::AccountStatusActive as i32);
            let b_active = b.status == Some(v1::AccountLifecycleStatus::AccountStatusActive as i32);
            let a_used = aq.map_or(0.0, |q| q.used_fraction);
            let b_used = bq.map_or(0.0, |q| q.used_fraction);
            b_active
                .cmp(&a_active)
                .then_with(|| a_used.total_cmp(&b_used))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a_id.cmp(b_id))
        });

        for model in models {
            let m_label = if model.label.is_empty() {
                model.model_key.as_str()
            } else {
                model.label.as_str()
            };
            let env_id = if model.host_environment_id.is_empty() {
                snapshot.environment_id.as_str()
            } else {
                model.host_environment_id.as_str()
            };
            let execution_mode = if env_id == agent_exec_env || agent_exec_env.is_empty() {
                v1::RouteExecutionMode::LocalExecution
            } else {
                v1::RouteExecutionMode::RemoteInferenceLocalExecution
            };
            let env_record = snapshot.environments.get(env_id);
            let env_name = env_record.map_or("", |e| e.name.as_str());
            let env_badge = env_record.and_then(|e| {
                if e.stale_since.is_some() {
                    Some(format!("{} · offline", e.name))
                } else if env_id != snapshot.environment_id {
                    match e.latency_ms {
                        Some(ms) => Some(format!("{} · {ms}ms", e.name)),
                        None => Some(e.name.clone()),
                    }
                } else {
                    None
                }
            });

            if accounts.is_empty() {
                let haystack = format!(
                    "{h_label} {h_key} {m_label} {} {pool_label} {env_name}",
                    model.model_key
                )
                .to_ascii_lowercase();
                if terms.iter().all(|t| haystack.contains(t.as_str())) {
                    out.push(RouteCandidate {
                        id: format!("route-{h_key}-{}-none", model.model_key),
                        harness_key: h_key.to_owned(),
                        harness_label: h_label.to_owned(),
                        model_key: model.model_key.clone(),
                        model_label: m_label.to_owned(),
                        account_key: String::new(),
                        account_label: String::new(),
                        pool_key: pool_key.to_owned(),
                        environment_id: env_id.to_owned(),
                        execution_mode,
                        quota_remaining_pct: None,
                        quota_label: "No account linked".to_owned(),
                        env_badge: env_badge.clone(),
                        health_color: theme::TERTIARY,
                        selectable: false,
                        is_current: false,
                    });
                }
                continue;
            }

            for &(acc_key, acc, worst_quota) in &accounts {
                let acc_label = if acc.label.is_empty() {
                    acc_key
                } else {
                    acc.label.as_str()
                };
                let haystack = format!(
                    "{h_label} {h_key} {m_label} {} {acc_label} {acc_key} {pool_label} {env_name}",
                    model.model_key
                )
                .to_ascii_lowercase();
                if !terms.iter().all(|t| haystack.contains(t.as_str())) {
                    continue;
                }

                let (health_color, status_note, selectable_account) = account_status_health(acc);
                let (quota_remaining_pct, quota_label) = if let Some(q) = worst_quota {
                    let (pct, text) =
                        format_quota_window(q, acc.measured_at.as_ref().map(|t| t.seconds));
                    let label = match status_note {
                        Some(note) => format!("{note} · {text}"),
                        None => text,
                    };
                    (Some(pct), label)
                } else if let (Some(used), Some(total)) = (acc.slots_used, acc.slots_total) {
                    (None, format!("{used}/{total} slots"))
                } else if let Some(note) = status_note {
                    (None, note.to_owned())
                } else {
                    (None, "Ready".to_owned())
                };

                let is_current = current.as_ref().is_some_and(|cur| {
                    cur.harness_key == h_key
                        && cur.model_key == model.model_key
                        && cur.account_key == acc_key
                });

                out.push(RouteCandidate {
                    id: format!("route-{h_key}-{}-{acc_key}", model.model_key),
                    harness_key: h_key.to_owned(),
                    harness_label: h_label.to_owned(),
                    model_key: model.model_key.clone(),
                    model_label: m_label.to_owned(),
                    account_key: acc_key.to_owned(),
                    account_label: acc_label.to_owned(),
                    pool_key: pool_key.to_owned(),
                    environment_id: env_id.to_owned(),
                    execution_mode,
                    quota_remaining_pct,
                    quota_label,
                    env_badge: env_badge.clone(),
                    health_color,
                    selectable: selectable_account && !pool_key.is_empty(),
                    is_current,
                });
            }
        }
    }
    out
}

fn route_picker_input(cx: &mut Context<DesktopSession>) -> Entity<TextInput> {
    input_for(
        ROUTE_PICKER_INPUT_KEY,
        TextInputConfig::single_line("Search models, harnesses, or accounts…"),
        cx,
    )
}

fn target_agent_and_harness(session: &DesktopSession) -> (Option<String>, String) {
    let target_id = session
        .route_picker_target_agent
        .clone()
        .or_else(|| session.composer_target_agent_id());
    let current_harness = target_id
        .as_deref()
        .map(|id| resolve_agent_route_view(&session.snapshot, id).harness_key)
        .unwrap_or_default();
    (target_id, current_harness)
}

fn sync_context_mode_for_index(
    session: &DesktopSession,
    candidates: &[RouteCandidate],
    selected_index: usize,
    current_harness: &str,
    cx: &mut Context<DesktopSession>,
) {
    let session_id = cx.entity_id();
    let mode = candidates
        .get(selected_index)
        .map(|cand| default_context_mode(current_harness, &cand.harness_key))
        .unwrap_or_else(|| {
            let fallback_harness = session
                .route_picker_target_agent
                .as_deref()
                .map(|id| resolve_agent_route_view(&session.snapshot, id).harness_key)
                .unwrap_or_default();
            default_context_mode(&fallback_harness, "")
        });
    let store = cx.default_global::<OverlayUiStore>();
    store
        .sessions
        .entry(session_id)
        .or_default()
        .route_picker
        .context_mode = mode;
}

pub(super) fn sync_route_picker_lifecycle(
    session: &DesktopSession,
    cx: &mut Context<DesktopSession>,
) {
    let session_id = cx.entity_id();
    let input = route_picker_input(cx);
    let input_id = input.entity_id();

    let need_sub = {
        let store = cx.default_global::<OverlayUiStore>();
        let state = store.sessions.entry(session_id).or_default();
        state
            .route_picker
            .sub
            .as_ref()
            .is_none_or(|(id, _)| *id != input_id)
    };
    if need_sub {
        let sub = cx.subscribe(&input, |session, _input, event: &TextInputEvent, cx| {
            if !session.route_picker_open {
                return;
            }
            let session_id = cx.entity_id();
            let (target_id, current_harness) = target_agent_and_harness(session);
            match event {
                TextInputEvent::Change(text) => {
                    let candidates =
                        build_route_candidates(&session.snapshot, target_id.as_deref(), text);
                    {
                        let store = cx.default_global::<OverlayUiStore>();
                        let st = &mut store.sessions.entry(session_id).or_default().route_picker;
                        st.search_query = text.clone();
                        st.selected_index = 0;
                        if let Some(child_ix) = route_list_child_index(&candidates, 0) {
                            st.scroll_handle.scroll_to_item(child_ix);
                        }
                    }
                    sync_context_mode_for_index(session, &candidates, 0, &current_harness, cx);
                    cx.notify();
                }
                TextInputEvent::Up => {
                    let query = cx
                        .default_global::<OverlayUiStore>()
                        .sessions
                        .entry(session_id)
                        .or_default()
                        .route_picker
                        .search_query
                        .clone();
                    let candidates =
                        build_route_candidates(&session.snapshot, target_id.as_deref(), &query);
                    if !candidates.is_empty() {
                        let next_idx = {
                            let store = cx.default_global::<OverlayUiStore>();
                            let st =
                                &mut store.sessions.entry(session_id).or_default().route_picker;
                            let cur = st.selected_index.min(candidates.len() - 1);
                            st.selected_index = if cur == 0 {
                                candidates.len() - 1
                            } else {
                                cur - 1
                            };
                            if let Some(child_ix) =
                                route_list_child_index(&candidates, st.selected_index)
                            {
                                st.scroll_handle.scroll_to_item(child_ix);
                            }
                            st.selected_index
                        };
                        sync_context_mode_for_index(
                            session,
                            &candidates,
                            next_idx,
                            &current_harness,
                            cx,
                        );
                        cx.notify();
                    }
                }
                TextInputEvent::Down => {
                    let query = cx
                        .default_global::<OverlayUiStore>()
                        .sessions
                        .entry(session_id)
                        .or_default()
                        .route_picker
                        .search_query
                        .clone();
                    let candidates =
                        build_route_candidates(&session.snapshot, target_id.as_deref(), &query);
                    if !candidates.is_empty() {
                        let next_idx = {
                            let store = cx.default_global::<OverlayUiStore>();
                            let st =
                                &mut store.sessions.entry(session_id).or_default().route_picker;
                            let cur = st.selected_index.min(candidates.len() - 1);
                            st.selected_index = (cur + 1) % candidates.len();
                            if let Some(child_ix) =
                                route_list_child_index(&candidates, st.selected_index)
                            {
                                st.scroll_handle.scroll_to_item(child_ix);
                            }
                            st.selected_index
                        };
                        sync_context_mode_for_index(
                            session,
                            &candidates,
                            next_idx,
                            &current_harness,
                            cx,
                        );
                        cx.notify();
                    }
                }
                TextInputEvent::Submit | TextInputEvent::SecondarySubmit => {
                    confirm_selected_route(session, cx);
                }
                TextInputEvent::TertiarySubmit | TextInputEvent::Tab(_) => {}
            }
        });
        let store = cx.default_global::<OverlayUiStore>();
        store
            .sessions
            .entry(session_id)
            .or_default()
            .route_picker
            .sub = Some((input_id, sub));
    }

    let was_open = cx
        .default_global::<OverlayUiStore>()
        .sessions
        .entry(session_id)
        .or_default()
        .route_picker
        .was_open;

    if session.route_picker_open && !was_open {
        input.update(cx, |i, cx| i.sync_external("", cx));
        let (target_id, current_harness) = target_agent_and_harness(session);
        let candidates = build_route_candidates(&session.snapshot, target_id.as_deref(), "");
        let initial_mode = candidates
            .first()
            .map(|c| default_context_mode(&current_harness, &c.harness_key))
            .unwrap_or(HandoffContextMode::SmartSummary);
        let store = cx.default_global::<OverlayUiStore>();
        let st = &mut store.sessions.entry(session_id).or_default().route_picker;
        st.was_open = true;
        st.pending_focus = true;
        st.search_query.clear();
        st.selected_index = 0;
        st.timing = HandoffTiming::AfterCurrentTurn;
        st.context_mode = initial_mode;
        st.open_gen = st.open_gen.wrapping_add(1);
        if let Some(child_ix) = route_list_child_index(&candidates, 0) {
            st.scroll_handle.scroll_to_item(child_ix);
        }
    } else if !session.route_picker_open && was_open {
        input.update(cx, |i, cx| i.sync_external("", cx));
        let store = cx.default_global::<OverlayUiStore>();
        let st = &mut store.sessions.entry(session_id).or_default().route_picker;
        st.was_open = false;
        st.pending_focus = false;
        st.search_query.clear();
        st.selected_index = 0;
    }
}

pub(super) fn confirm_candidate(
    session: &mut DesktopSession,
    candidate: &RouteCandidate,
    timing: HandoffTiming,
    context_mode: HandoffContextMode,
    cx: &mut Context<DesktopSession>,
) {
    let Some(target_agent_id) = session
        .route_picker_target_agent
        .clone()
        .or_else(|| session.composer_target_agent_id())
    else {
        session.route_picker_open = false;
        session.route_picker_target_agent = None;
        session.push_error_toast("No target agent selected for handoff", None, cx);
        return;
    };
    if !candidate.selectable {
        session.push_error_toast(
            format!("{} is currently unavailable", candidate.display_label()),
            Some(SharedString::from(candidate.quota_label.clone())),
            cx,
        );
        return;
    }
    let session_id = cx.entity_id();
    let input = route_picker_input(cx);
    input.update(cx, |i, cx| i.sync_external("", cx));
    {
        let store = cx.default_global::<OverlayUiStore>();
        let st = &mut store.sessions.entry(session_id).or_default().route_picker;
        st.was_open = false;
        st.pending_focus = false;
        st.search_query.clear();
    }
    session.handoff_agent_route(
        &target_agent_id,
        StagedHandoff {
            target_route: candidate.to_route_target(),
            account_key: candidate.account_key.clone(),
            display_label: candidate.display_label(),
            context_mode,
            timing,
        },
        cx,
    );
}

fn confirm_selected_route(session: &mut DesktopSession, cx: &mut Context<DesktopSession>) {
    let session_id = cx.entity_id();
    let (query, selected_idx, timing, context_mode) = {
        let store = cx.default_global::<OverlayUiStore>();
        let st = &store.sessions.entry(session_id).or_default().route_picker;
        (
            st.search_query.clone(),
            st.selected_index,
            st.timing,
            st.context_mode,
        )
    };
    let (target_id, _) = target_agent_and_harness(session);
    let candidates = build_route_candidates(&session.snapshot, target_id.as_deref(), &query);
    if let Some(candidate) = candidates.get(selected_idx.min(candidates.len().saturating_sub(1))) {
        confirm_candidate(session, candidate, timing, context_mode, cx);
    }
}

pub(super) fn render_route_picker(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let rect = clamped_route_picker_rect(layout);
    let session_id = cx.entity_id();
    let input = route_picker_input(cx);
    let input_focus = input.focus_handle(cx);

    let (target_id, current_harness) = target_agent_and_harness(session);
    let current_view = target_id
        .as_deref()
        .map(|id| resolve_agent_route_view(&session.snapshot, id));
    let target_title = target_id
        .as_deref()
        .and_then(|id| session.agent(id))
        .map(|a| a.title.clone())
        .unwrap_or_else(|| "Active agent".to_owned());

    let (query, raw_selected, timing, context_mode, open_gen, scroll_handle) = {
        let store = cx.default_global::<OverlayUiStore>();
        let st = &store.sessions.entry(session_id).or_default().route_picker;
        (
            st.search_query.clone(),
            st.selected_index,
            st.timing,
            st.context_mode,
            st.open_gen,
            st.scroll_handle.clone(),
        )
    };

    let candidates = build_route_candidates(&session.snapshot, target_id.as_deref(), &query);
    let selected_idx = if candidates.is_empty() {
        0
    } else {
        raw_selected.min(candidates.len() - 1)
    };
    let selected_candidate = candidates.get(selected_idx).cloned();

    let header = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(12.0))
        .pt(px(10.0))
        .pb(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .min_w_0()
                .child(components::icon("arrow-left-right", 13.0, theme::ACCENT))
                .child(
                    components::text(
                        theme::size::CHROME + bump,
                        theme::INK,
                        format!("Hand off · {target_title}"),
                    )
                    .font_weight(FontWeight::MEDIUM)
                    .truncate(),
                )
                .children(current_view.as_ref().map(|view| {
                    components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::TERTIARY,
                        format!("Current: {}", view.display_full),
                    )
                    .truncate()
                })),
        )
        .child(
            overlay_keycap("Esc")
                .id("route-picker-esc")
                .cursor_pointer()
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    s.route_picker_open = false;
                    s.route_picker_target_agent = None;
                    cx.notify();
                })),
        );

    let focus_for_click = input_focus.clone();
    let search_bar = div()
        .id("route-picker-search-bar")
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .h(px(36.0))
        .mx(px(10.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::INPUT_EDGE)
        .cursor_text()
        .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            window.focus(&focus_for_click, cx);
        }))
        .child(components::icon("search", 14.0, theme::MUTED))
        .child(div().flex_1().min_w_0().child(input.clone()));

    let mut list = div()
        .id("route-picker-results-scroll")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .px(px(10.0))
        .pt(px(8.0))
        .pb(px(10.0))
        .overflow_y_scroll()
        .track_scroll(&scroll_handle);

    if candidates.is_empty() {
        list = list.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .py(px(28.0))
                .gap(px(4.0))
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::MUTED,
                    "No matching connected routes",
                ))
                .child(components::text(
                    theme::size::TRAY_LABEL + bump,
                    theme::TERTIARY,
                    "Connect a harness or adjust your search query.",
                )),
        );
    } else {
        let mut last_harness = String::new();
        for (idx, candidate) in candidates.iter().enumerate() {
            if candidate.harness_key != last_harness {
                let mut label_el =
                    components::section_label(candidate.harness_label.to_ascii_uppercase())
                        .px(px(8.0))
                        .pb(px(3.0));
                label_el = if last_harness.is_empty() {
                    label_el.pt(px(2.0))
                } else {
                    label_el.pt(px(8.0))
                };
                list = list.child(label_el);
                last_harness = candidate.harness_key.clone();
            }

            let is_selected = idx == selected_idx;
            let cand_for_click = candidate.clone();
            let cur_harness_for_click = current_harness.clone();
            let child_ix = route_list_child_index(&candidates, idx);
            let row = render_route_row(candidate, is_selected, bump).on_click(cx.listener(
                move |s, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let was_selected = cx
                        .default_global::<OverlayUiStore>()
                        .sessions
                        .entry(session_id)
                        .or_default()
                        .route_picker
                        .selected_index
                        == idx;
                    let next_mode =
                        default_context_mode(&cur_harness_for_click, &cand_for_click.harness_key);
                    if was_selected {
                        let (cur_timing, cur_mode) = {
                            let store = cx.default_global::<OverlayUiStore>();
                            let st = &store.sessions.entry(session_id).or_default().route_picker;
                            (st.timing, st.context_mode)
                        };
                        confirm_candidate(s, &cand_for_click, cur_timing, cur_mode, cx);
                    } else {
                        let store = cx.default_global::<OverlayUiStore>();
                        let st = &mut store.sessions.entry(session_id).or_default().route_picker;
                        st.selected_index = idx;
                        st.context_mode = next_mode;
                        if let Some(ix) = child_ix {
                            st.scroll_handle.scroll_to_item(ix);
                        }
                        cx.notify();
                    }
                },
            ));
            list = list.child(row);
        }
    }

    let timing_control = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::HAIRLINE)
        .child(
            segment_button(
                "route-timing-after-turn",
                "After this turn",
                timing == HandoffTiming::AfterCurrentTurn,
                bump,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.default_global::<OverlayUiStore>()
                    .sessions
                    .entry(session_id)
                    .or_default()
                    .route_picker
                    .timing = HandoffTiming::AfterCurrentTurn;
                cx.notify();
            })),
        )
        .child(
            segment_button(
                "route-timing-immediate",
                "Hand off now",
                timing == HandoffTiming::Immediate,
                bump,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.default_global::<OverlayUiStore>()
                    .sessions
                    .entry(session_id)
                    .or_default()
                    .route_picker
                    .timing = HandoffTiming::Immediate;
                cx.notify();
            })),
        );

    let context_control = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::HAIRLINE)
        .child(
            segment_button(
                "route-ctx-smart-summary",
                "Smart summary",
                context_mode == HandoffContextMode::SmartSummary,
                bump,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.default_global::<OverlayUiStore>()
                    .sessions
                    .entry(session_id)
                    .or_default()
                    .route_picker
                    .context_mode = HandoffContextMode::SmartSummary;
                cx.notify();
            })),
        )
        .child(
            segment_button(
                "route-ctx-full-context",
                "Full context",
                context_mode == HandoffContextMode::FullContext,
                bump,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.default_global::<OverlayUiStore>()
                    .sessions
                    .entry(session_id)
                    .or_default()
                    .route_picker
                    .context_mode = HandoffContextMode::FullContext;
                cx.notify();
            })),
        )
        .child(
            segment_button(
                "route-ctx-fresh-start",
                "Fresh start",
                context_mode == HandoffContextMode::FreshStart,
                bump,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.default_global::<OverlayUiStore>()
                    .sessions
                    .entry(session_id)
                    .or_default()
                    .route_picker
                    .context_mode = HandoffContextMode::FreshStart;
                cx.notify();
            })),
        );

    let confirm_label = match timing {
        HandoffTiming::AfterCurrentTurn => "Stage switch",
        HandoffTiming::Immediate => "Hand off now",
    };

    let controls_band = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(timing_control)
                .child(context_control),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(footer_hint("↑↓", "Navigate", bump))
                        .child(footer_hint("↵", "Confirm", bump))
                        .child(
                            div()
                                .id("route-picker-all-routes")
                                .cursor_pointer()
                                .child(components::text(
                                    theme::size::TRAY_LABEL + bump,
                                    theme::ACCENT,
                                    "All routes",
                                ))
                                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    s.route_picker_open = false;
                                    s.route_picker_target_agent = None;
                                    s.active_management =
                                        Some(ManagementView::Routing(RoutingTab::Registry));
                                    cx.notify();
                                })),
                        ),
                )
                .child(if let Some(cand) = selected_candidate {
                    if cand.selectable {
                        components::primary_button("route-picker-confirm", confirm_label)
                            .h(px(26.0))
                            .px(px(10.0))
                            .gap(px(6.0))
                            .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                confirm_candidate(s, &cand, timing, context_mode, cx);
                            }))
                            .into_any_element()
                    } else {
                        components::disabled_cta(
                            "route-picker-confirm-disabled",
                            confirm_label,
                            cand.quota_label.clone(),
                        )
                        .h(px(26.0))
                        .px(px(10.0))
                        .into_any_element()
                    }
                } else {
                    components::disabled_cta(
                        "route-picker-confirm-empty",
                        confirm_label,
                        "Select a connected route",
                    )
                    .h(px(26.0))
                    .px(px(10.0))
                    .into_any_element()
                }),
        );

    let surface = components::l5_surface()
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden()
        .child(auto_focus_hook(
            input_focus,
            session_id,
            AutoFocusSlot::RoutePicker,
        ))
        .child(top_highlight_seam())
        .child(header)
        .child(search_bar)
        .child(list)
        .child(controls_band);

    let card_body = if cx.reduce_motion() {
        surface.into_any_element()
    } else {
        surface
            .with_animation(
                SharedString::from(format!("route-picker-anim-{open_gen}")),
                Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint),
                |el, delta| el.opacity(0.2 + 0.8 * delta),
            )
            .into_any_element()
    };

    div()
        .absolute()
        .inset_0()
        .child(
            components::scrim("route-picker-backdrop", theme::POPOVER_SCRIM_ALPHA)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    s.route_picker_open = false;
                    s.route_picker_target_agent = None;
                    cx.notify();
                })),
        )
        .child(
            placed(rect)
                .id("route-picker-card")
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(card_body),
        )
        .into_any_element()
}

fn render_route_row(
    candidate: &RouteCandidate,
    active: bool,
    bump: f32,
) -> gpui::Stateful<gpui::Div> {
    let mut left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .flex_1()
        .min_w_0()
        .child(
            div()
                .size(px(7.0))
                .rounded_full()
                .flex_none()
                .bg(candidate.health_color),
        )
        .child(
            components::text(
                theme::size::NODE_TITLE + bump,
                if candidate.selectable {
                    theme::INK
                } else {
                    theme::MUTED
                },
                candidate.display_label(),
            )
            .font_weight(FontWeight::MEDIUM)
            .truncate(),
        );
    if candidate.is_current {
        left = left.child(
            div()
                .flex_none()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(theme::TINT)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::ACCENT,
                    "Current",
                )),
        );
    }

    let mut right = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(6.0));
    if let Some(env_badge) = &candidate.env_badge {
        right = right.child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            env_badge.clone(),
        ));
    }
    let quota_color = match candidate.quota_remaining_pct {
        Some(pct) if pct <= 15 => AgentState::Failed.color(),
        Some(pct) if pct <= 35 => AgentState::NeedsYou.color(),
        Some(_) => theme::MUTED,
        None => theme::TERTIARY,
    };
    right = right
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            quota_color,
            candidate.quota_label.clone(),
        ))
        .child(
            div()
                .flex_none()
                .w(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .children(active.then(|| components::icon("check", 13.0, theme::ACCENT))),
        );

    let row = div()
        .id(SharedString::from(candidate.id.clone()))
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .h(px(34.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .border_1()
        .cursor_pointer()
        .child(left)
        .child(right);
    if active {
        row.bg(theme::TINT)
            .border_color(theme::ACCENT.alpha(0.7))
            .hover(|s| s.bg(theme::TINT).border_color(theme::ACCENT))
    } else {
        row.border_color(gpui::transparent_black())
            .hover(|s| s.bg(theme::PALETTE))
    }
}

fn segment_button(
    id: &'static str,
    label: &'static str,
    active: bool,
    bump: f32,
) -> gpui::Stateful<gpui::Div> {
    let mut el = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(22.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .child(label);
    if active {
        el = el.bg(theme::TINT).text_color(theme::INK);
    } else {
        el = el
            .text_color(theme::MUTED)
            .hover(|s| s.bg(theme::RAISED).text_color(theme::BODY));
    }
    el
}
