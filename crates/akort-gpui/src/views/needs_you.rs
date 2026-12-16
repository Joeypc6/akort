//! Needs you: cross-thread inbox, blocking first, explicit Send answer, approvals and failback.

use std::collections::{HashMap, HashSet};

use akort_client::shadow::atlas::PR_92;
use gpui::{
    AnyElement, ClickEvent, Context, FocusHandle, FontWeight, Global, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    Subscription, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, PANEL_TOOLBAR_H};
use crate::session::{DesktopSession, DetailsSubView, PanelTab, resolve_agent_route_view};
use crate::text_input::{self, TextInputConfig, TextInputEvent};
use crate::theme::{self, AgentState};
use crate::v1;
use crate::views::shortcuts;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InboxFilter {
    #[default]
    All,
    Blocking,
    Approvals,
    Ci,
}

impl InboxFilter {
    const ALL: [InboxFilter; 4] = [
        InboxFilter::All,
        InboxFilter::Blocking,
        InboxFilter::Approvals,
        InboxFilter::Ci,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Blocking => "Blocking",
            Self::Approvals => "Approvals",
            Self::Ci => "CI",
        }
    }
}

#[derive(Default)]
struct NeedsYouUiState {
    filter: InboxFilter,
    focused_card_index: usize,
    chosen_options: HashMap<String, String>,
    expanded_commands: HashSet<String>,
    subscriptions: HashMap<String, Subscription>,
    focus_handle: Option<FocusHandle>,
}

impl Global for NeedsYouUiState {}

struct SourceInfo {
    agent_id: String,
    title: String,
    detail: String,
    role_key: String,
    thread_title: Option<String>,
    resolvable: bool,
    can_switch_back: bool,
}

fn request_id(req: &v1::OwnerRequest) -> String {
    req.r#ref
        .as_ref()
        .map_or_else(String::new, |r| r.id.clone())
}

fn answer_input_key(req_id: &str) -> String {
    format!("needs-you-answer-{req_id}")
}

fn resolve_source_info(session: &DesktopSession, req: &v1::OwnerRequest) -> SourceInfo {
    let resolved = session.snapshot.needs_you_source(req);
    let agent = session.agent(&req.source_id);
    let title = resolved
        .agent_title
        .map(str::to_owned)
        .or_else(|| agent.map(|a| a.title.clone()))
        .unwrap_or_else(|| req.source_id.clone());
    let role_key = resolved
        .agent_role
        .map(str::to_owned)
        .or_else(|| agent.map(|a| a.role_key.clone()))
        .unwrap_or_default();
    let detail = if let Some(a) = agent {
        if a.execution_environment_id == "env-studio" {
            "Studio".to_owned()
        } else if !role_key.is_empty() {
            capitalize(&role_key)
        } else {
            "Agent".to_owned()
        }
    } else if !role_key.is_empty() {
        capitalize(&role_key)
    } else {
        "Agent".to_owned()
    };
    let thread_title = resolved
        .mission_title
        .map(str::to_owned)
        .or_else(|| resolved.mission_id.map(str::to_owned));
    let resolvable = session.resolve_agent_target(&req.source_id).is_some();
    let can_switch_back =
        resolve_agent_route_view(&session.snapshot, &req.source_id).can_switch_back;
    SourceInfo {
        agent_id: req.source_id.clone(),
        title,
        detail,
        role_key,
        thread_title,
        resolvable,
        can_switch_back,
    }
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn matches_filter(req: &v1::OwnerRequest, filter: InboxFilter) -> bool {
    match filter {
        InboxFilter::All => true,
        InboxFilter::Blocking => req.blocking,
        InboxFilter::Approvals => matches!(
            req.body,
            Some(v1::owner_request::Body::Approval(_) | v1::owner_request::Body::Grant(_))
        ),
        InboxFilter::Ci => matches!(req.body, Some(v1::owner_request::Body::FailedCi(_))),
    }
}

fn approval_preview_lines(approval: &v1::ApprovalBody) -> Option<Vec<(String, bool)>> {
    let mut lines = Vec::new();
    if let Some(cmd) = approval
        .command_preview
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push((cmd.to_owned(), true));
    }
    if let Some(payload) = approval
        .payload_preview
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push((payload.to_owned(), false));
    }
    (!lines.is_empty()).then_some(lines)
}

fn failed_ci_display(ci: &v1::FailedCiBody) -> (Option<&str>, Option<&str>) {
    let location = ci
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let excerpt = ci
        .excerpt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    (location, excerpt)
}

fn step_card_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let clamped = current.min(len - 1) as isize;
    (clamped + delta).clamp(0, (len - 1) as isize) as usize
}

fn digit_key_to_option_index(key: &str) -> Option<usize> {
    let bytes = key.as_bytes();
    if bytes.len() == 1 && (b'1'..=b'9').contains(&bytes[0]) {
        Some((bytes[0] - b'1') as usize)
    } else {
        None
    }
}

fn build_decision_answer(
    chosen_option: &str,
    custom_text: &str,
    environment_id: &str,
) -> Option<v1::RequestAnswer> {
    let trimmed_custom = custom_text.trim();
    if !trimmed_custom.is_empty() {
        return Some(v1::RequestAnswer {
            answer: Some(v1::request_answer::Answer::CustomRef(v1::Ref {
                kind: "custom_answer".to_owned(),
                id: trimmed_custom.to_owned(),
                revision: 1,
                environment_id: environment_id.to_owned(),
            })),
        });
    }
    if !chosen_option.is_empty() {
        return Some(v1::RequestAnswer {
            answer: Some(v1::request_answer::Answer::OptionKey(
                chosen_option.to_owned(),
            )),
        });
    }
    None
}

fn ensure_answer_input(
    req_id: &str,
    default_option: String,
    cx: &mut Context<DesktopSession>,
) -> gpui::Entity<text_input::TextInput> {
    let key = answer_input_key(req_id);
    let input = text_input::input_for(
        &key,
        TextInputConfig::single_line("Type a custom answer…"),
        cx,
    );
    let subscribed = cx
        .try_global::<NeedsYouUiState>()
        .is_some_and(|s| s.subscriptions.contains_key(&key));
    if !subscribed {
        let req_id_owned = req_id.to_owned();
        let input_for_sub = input.clone();
        let sub = cx.subscribe(&input, move |session, _entity, event, cx| match event {
            TextInputEvent::Change(_) => cx.notify(),
            TextInputEvent::Submit | TextInputEvent::SecondarySubmit => {
                let custom = input_for_sub.read(cx).text().to_owned();
                let chosen = cx
                    .try_global::<NeedsYouUiState>()
                    .and_then(|ui| ui.chosen_options.get(&req_id_owned).cloned())
                    .unwrap_or_else(|| default_option.clone());
                let env_id = session.snapshot.environment_id.clone();
                if let Some(answer) = build_decision_answer(&chosen, &custom, &env_id) {
                    session.answer_request(&req_id_owned, answer, cx);
                    input_for_sub.update(cx, |i, cx| i.clear(cx));
                }
            }
            _ => {}
        });
        cx.default_global::<NeedsYouUiState>()
            .subscriptions
            .insert(key, sub);
    }
    input
}

fn jump_to_agent(session: &mut DesktopSession, agent_id: &str, cx: &mut Context<DesktopSession>) {
    session.open_agent_inline_by_id(agent_id, cx);
    session.request_reveal_agent(agent_id.to_owned(), cx);
}

fn render_agent_source_link(
    info: &SourceInfo,
    element_id: impl Into<SharedString>,
    show_role_icon: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let label = match &info.thread_title {
        Some(thread) => format!("{} · {} · {thread}", info.title, info.detail),
        None => format!("{} · {}", info.title, info.detail),
    };
    let mut inner = div().flex().flex_row().items_center().gap(px(6.0));
    if show_role_icon {
        inner = inner.child(components::icon(
            theme::role_icon_name(&info.role_key),
            13.0,
            theme::MUTED,
        ));
    }
    inner = inner.child(
        components::text(theme::size::CHROME_SMALL + bump, theme::MUTED, label)
            .font_weight(FontWeight::MEDIUM),
    );
    if !info.resolvable {
        return inner.into_any_element();
    }
    let agent_id = info.agent_id.clone();
    inner
        .id(element_id.into())
        .px(px(4.0))
        .py(px(2.0))
        .mx(px(-4.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme::ON_PRIMARY.alpha(0.05)))
        .child(components::icon("chevron-right", 12.0, theme::TERTIARY))
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            jump_to_agent(s, &agent_id, cx);
        }))
        .into_any_element()
}

fn render_decision_source_heading(
    info: &SourceInfo,
    req_id: &str,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let mut title_row = div().flex().flex_row().items_center().gap(px(5.0)).child(
        components::text(
            theme::size::NODE_TITLE + bump,
            theme::INK,
            info.title.clone(),
        )
        .font_weight(FontWeight::SEMIBOLD),
    );
    if info.resolvable {
        title_row = title_row.child(components::icon("chevron-right", 13.0, theme::TERTIARY));
    }

    let thread_context = match &info.thread_title {
        Some(thread) => format!("Thread · {thread}"),
        None => info.detail.clone(),
    };

    let heading = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(components::role_tile(&info.role_key))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(title_row)
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::TERTIARY,
                    thread_context,
                )),
        );

    if !info.resolvable {
        return heading.into_any_element();
    }

    let agent_id = info.agent_id.clone();
    heading
        .id(SharedString::from(format!("decision-source-{req_id}")))
        .px(px(6.0))
        .py(px(4.0))
        .mx(px(-6.0))
        .rounded(px(7.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme::ON_PRIMARY.alpha(0.04)))
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            jump_to_agent(s, &agent_id, cx);
        }))
        .into_any_element()
}

fn render_switch_back_button(
    agent_id: &str,
    element_id: String,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let id_for_click = agent_id.to_owned();
    components::secondary_button(SharedString::from(element_id), "Switch back")
        .gap(px(5.0))
        .child(components::icon("rotate-ccw", 12.0, theme::ACCENT))
        .tooltip(components::text_tooltip(
            "Switch agent back to its primary route",
        ))
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.failback_agent(&id_for_click, cx);
        }))
        .into_any_element()
}

fn confirm_focused_request(
    session: &mut DesktopSession,
    req: &v1::OwnerRequest,
    cx: &mut Context<DesktopSession>,
) {
    let req_id = request_id(req);
    match &req.body {
        Some(v1::owner_request::Body::Decision(decision)) => {
            let default_opt = decision
                .options
                .iter()
                .find(|o| o.recommended)
                .or_else(|| decision.options.first())
                .map(|o| o.option_key.clone())
                .unwrap_or_default();
            let chosen = cx
                .try_global::<NeedsYouUiState>()
                .and_then(|ui| ui.chosen_options.get(&req_id).cloned())
                .unwrap_or(default_opt);
            let key = answer_input_key(&req_id);
            let input = text_input::input_for(
                &key,
                TextInputConfig::single_line("Type a custom answer…"),
                cx,
            );
            let custom = input.read(cx).text().to_owned();
            let env_id = session.snapshot.environment_id.clone();
            if let Some(answer) = build_decision_answer(&chosen, &custom, &env_id) {
                session.answer_request(&req_id, answer, cx);
                input.update(cx, |i, cx| i.clear(cx));
            }
        }
        Some(v1::owner_request::Body::Approval(_)) => {
            session.answer_request(
                &req_id,
                v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::Approval(
                        v1::ApprovalDecision::AllowOnce as i32,
                    )),
                },
                cx,
            );
        }
        Some(v1::owner_request::Body::Grant(_)) => {
            session.answer_request(
                &req_id,
                v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::Approval(
                        v1::ApprovalDecision::AllowScope as i32,
                    )),
                },
                cx,
            );
        }
        Some(v1::owner_request::Body::FailedCi(_)) => {
            session.answer_request(
                &req_id,
                v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::OptionKey(
                        "assign-lead".to_owned(),
                    )),
                },
                cx,
            );
        }
        Some(v1::owner_request::Body::Escalation(_)) => {
            session.answer_request(
                &req_id,
                v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::OptionKey("ack".to_owned())),
                },
                cx,
            );
        }
        Some(
            v1::owner_request::Body::ModelApproval(_) | v1::owner_request::Body::BrowserOrigin(_),
        )
        | None => {}
    }
}

/// Fills `layout.panel` (36px context bar + cross-thread request inbox).
pub fn render_needs_you(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let open = session.snapshot.open_requests();
    let total_count = open.len();
    let blocking_count = open.iter().filter(|r| r.blocking).count();

    let existing_handle = cx
        .try_global::<NeedsYouUiState>()
        .and_then(|ui| ui.focus_handle.clone());
    let focus_handle = match existing_handle {
        Some(handle) => handle,
        None => {
            let handle = cx.focus_handle();
            cx.default_global::<NeedsYouUiState>().focus_handle = Some(handle.clone());
            handle
        }
    };
    let (filter, raw_focus_idx) = cx
        .try_global::<NeedsYouUiState>()
        .map(|ui| (ui.filter, ui.focused_card_index))
        .unwrap_or_default();

    let filtered: Vec<&v1::OwnerRequest> = open
        .iter()
        .copied()
        .filter(|r| matches_filter(r, filter))
        .collect();

    let request_sources: HashSet<&str> = open.iter().map(|r| r.source_id.as_str()).collect();
    let standalone_failbacks: Vec<String> = if filter == InboxFilter::All {
        session
            .snapshot
            .agents
            .keys()
            .filter(|id| {
                !request_sources.contains(id.as_str())
                    && resolve_agent_route_view(&session.snapshot, id).can_switch_back
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let total_cards = filtered.len() + standalone_failbacks.len();
    let focused_idx = if total_cards == 0 {
        0
    } else {
        raw_focus_idx.min(total_cards - 1)
    };

    let count_label = format!(
        "{total_count} {} · {blocking_count} blocking",
        if total_count == 1 {
            "request"
        } else {
            "requests"
        }
    );

    let toolbar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(PANEL_TOOLBAR_H))
        .px(px(14.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .bg(theme::BG)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(components::icon("inbox", 14.0, theme::MUTED))
                .child(
                    components::text(theme::size::CHROME + bump, theme::INK, count_label)
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .pl(px(8.0))
                        .child(components::keycap("j/k"))
                        .child(components::keycap("1-9"))
                        .child(components::keycap(shortcuts::chord("↵"))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .children(InboxFilter::ALL.into_iter().map(|tab| {
                    let active = filter == tab;
                    components::pill_chip(tab.label(), active)
                        .id(SharedString::from(format!("inbox-filter-{}", tab.label())))
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            let ui = cx.default_global::<NeedsYouUiState>();
                            ui.filter = tab;
                            ui.focused_card_index = 0;
                            cx.notify();
                        }))
                })),
        );

    let body = if filtered.is_empty() && standalone_failbacks.is_empty() {
        render_empty_state(total_count == 0, filter, bump, cx)
    } else {
        let mut primary_used = false;
        let mut cards = div()
            .id("needs-you-scroll")
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(16.0))
            .overflow_y_scroll();

        for (idx, req) in filtered.iter().copied().enumerate() {
            let is_focused = idx == focused_idx;
            match &req.body {
                Some(v1::owner_request::Body::Decision(decision)) => {
                    let use_primary = !primary_used;
                    primary_used = true;
                    cards = cards.child(render_decision_card(
                        session,
                        req,
                        decision,
                        use_primary,
                        is_focused,
                        bump,
                        cx,
                    ));
                }
                Some(v1::owner_request::Body::Approval(approval)) => {
                    let use_primary = !primary_used;
                    if use_primary {
                        primary_used = true;
                    }
                    cards = cards.child(render_approval_card(
                        session,
                        req,
                        approval,
                        use_primary,
                        is_focused,
                        bump,
                        cx,
                    ));
                }
                Some(v1::owner_request::Body::FailedCi(ci)) => {
                    let use_primary = !primary_used;
                    primary_used = true;
                    cards = cards.child(render_failed_ci_card(
                        session,
                        req,
                        ci,
                        use_primary,
                        is_focused,
                        bump,
                        cx,
                    ));
                }
                Some(v1::owner_request::Body::Grant(grant)) => {
                    cards =
                        cards.child(render_grant_card(session, req, grant, is_focused, bump, cx));
                }
                Some(v1::owner_request::Body::Escalation(esc)) => {
                    cards = cards.child(render_escalation_card(
                        session, req, esc, is_focused, bump, cx,
                    ));
                }
                Some(
                    v1::owner_request::Body::ModelApproval(_)
                    | v1::owner_request::Body::BrowserOrigin(_),
                )
                | None => {}
            }
        }

        for (fb_offset, agent_id) in standalone_failbacks.iter().enumerate() {
            let is_focused = filtered.len() + fb_offset == focused_idx;
            cards = cards.child(render_failback_card(
                session, agent_id, is_focused, bump, cx,
            ));
        }

        cards.into_any_element()
    };

    div()
        .id("needs-you-root")
        .track_focus(&focus_handle)
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .on_key_down(
            cx.listener(move |session, event: &KeyDownEvent, window, cx| {
                let ks = &event.keystroke;
                let primary = shortcuts::is_primary_mod(&ks.modifiers);
                let input_focused = text_input::is_any_text_input_focused(window, cx);
                let cur_filter = cx
                    .try_global::<NeedsYouUiState>()
                    .map(|s| s.filter)
                    .unwrap_or_default();
                let open_reqs: Vec<v1::OwnerRequest> = session
                    .snapshot
                    .open_requests()
                    .into_iter()
                    .filter(|r| matches_filter(r, cur_filter))
                    .cloned()
                    .collect();
                let req_sources: HashSet<String> =
                    open_reqs.iter().map(|r| r.source_id.clone()).collect();
                let failback_ids: Vec<String> = if cur_filter == InboxFilter::All {
                    session
                        .snapshot
                        .agents
                        .keys()
                        .filter(|id| {
                            !req_sources.contains(id.as_str())
                                && resolve_agent_route_view(&session.snapshot, id).can_switch_back
                        })
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                let card_count = open_reqs.len() + failback_ids.len();
                if card_count == 0 {
                    return;
                }

                if primary && ks.key == "enter" && !ks.modifiers.shift && !ks.modifiers.alt {
                    let idx = cx
                        .try_global::<NeedsYouUiState>()
                        .map_or(0, |ui| ui.focused_card_index)
                        .min(card_count - 1);
                    if let Some(req) = open_reqs.get(idx) {
                        confirm_focused_request(session, req, cx);
                    } else if let Some(agent_id) = failback_ids.get(idx - open_reqs.len()) {
                        session.failback_agent(agent_id, cx);
                    }
                    cx.stop_propagation();
                    return;
                }

                if input_focused || primary || ks.modifiers.alt {
                    return;
                }

                match ks.key.as_str() {
                    "j" => {
                        let ui = cx.default_global::<NeedsYouUiState>();
                        ui.focused_card_index =
                            step_card_index(ui.focused_card_index, 1, card_count);
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "k" => {
                        let ui = cx.default_global::<NeedsYouUiState>();
                        ui.focused_card_index =
                            step_card_index(ui.focused_card_index, -1, card_count);
                        cx.notify();
                        cx.stop_propagation();
                    }
                    key => {
                        if let Some(opt_idx) = digit_key_to_option_index(key) {
                            let idx = cx
                                .try_global::<NeedsYouUiState>()
                                .map_or(0, |ui| ui.focused_card_index)
                                .min(card_count - 1);
                            if let Some(req) = open_reqs.get(idx)
                                && let Some(v1::owner_request::Body::Decision(decision)) = &req.body
                                && let Some(opt) = decision.options.get(opt_idx)
                            {
                                let req_id = request_id(req);
                                cx.default_global::<NeedsYouUiState>()
                                    .chosen_options
                                    .insert(req_id.clone(), opt.option_key.clone());
                                let input = text_input::input_for(
                                    &answer_input_key(&req_id),
                                    TextInputConfig::single_line("Type a custom answer…"),
                                    cx,
                                );
                                input.update(cx, |i, cx| i.clear(cx));
                                cx.notify();
                                cx.stop_propagation();
                            }
                        }
                    }
                }
            }),
        )
        .child(toolbar)
        .child(body)
        .into_any_element()
}

fn render_empty_state(
    all_clear: bool,
    filter: InboxFilter,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let mut box_el = div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(24.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.0))
                .rounded(px(8.0))
                .bg(theme::STATUS_POSITIVE)
                .child(components::icon("check", 16.0, AgentState::Running.color())),
        )
        .child(
            components::text(
                theme::size::HEADING + bump,
                theme::INK,
                if all_clear {
                    "All clear — no agents waiting on you".to_owned()
                } else {
                    format!("No {} requests open", filter.label().to_lowercase())
                },
            )
            .font_weight(FontWeight::MEDIUM),
        );
    if !all_clear {
        box_el = box_el.child(
            components::secondary_button("inbox-clear-filter", "Show all").on_click(cx.listener(
                |_, _: &ClickEvent, _, cx| {
                    let ui = cx.default_global::<NeedsYouUiState>();
                    ui.filter = InboxFilter::All;
                    ui.focused_card_index = 0;
                    cx.notify();
                },
            )),
        );
    }
    box_el.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_decision_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    decision: &v1::DecisionBody,
    use_primary: bool,
    focused: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = resolve_source_info(session, req);
    let default_opt = decision
        .options
        .iter()
        .find(|o| o.recommended)
        .or_else(|| decision.options.first())
        .map(|o| o.option_key.clone())
        .unwrap_or_default();

    let chosen_key = cx
        .try_global::<NeedsYouUiState>()
        .and_then(|s| s.chosen_options.get(&req_id).cloned())
        .unwrap_or_else(|| default_opt.clone());

    let custom_input_entity = ensure_answer_input(&req_id, default_opt, cx);
    let custom_text = custom_input_entity.read(cx).text().to_owned();
    let can_submit = !custom_text.trim().is_empty() || !chosen_key.is_empty();

    let blocking_consequence = req
        .blocking
        .then_some("Blocks downstream thread lanes until answered");

    let source_heading = render_decision_source_heading(&source, &req_id, bump, cx);

    let mut card_header_text = div().flex().flex_col().gap(px(2.0)).child(
        components::text(
            theme::size::CHROME_SMALL + bump,
            theme::NEEDS_YOU_DOT,
            if req.blocking {
                "Blocking decision"
            } else {
                "Decision"
            },
        )
        .font_weight(FontWeight::MEDIUM),
    );
    if let Some(consequence) = blocking_consequence {
        card_header_text = card_header_text.child(components::text(
            theme::size::CHROME_SMALL + bump,
            theme::MUTED,
            consequence,
        ));
    }

    let card_header = div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.0))
                .rounded(px(7.0))
                .bg(theme::STATUS_WARN)
                .child(components::icon(
                    AgentState::NeedsYou.icon_name(),
                    14.0,
                    theme::NEEDS_YOU_DOT,
                )),
        )
        .child(card_header_text);

    let options_col =
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(decision.options.iter().enumerate().map(|(opt_idx, opt)| {
                let active = chosen_key == opt.option_key && custom_text.trim().is_empty();
                let req_id_opt = req_id.clone();
                let opt_key = opt.option_key.clone();
                let input_to_clear = custom_input_entity.clone();

                let mut radio_dot = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(16.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if active {
                        theme::ACCENT
                    } else {
                        theme::EDGE_IDLE
                    });
                if active {
                    radio_dot =
                        radio_dot.child(div().size(px(6.0)).rounded_full().bg(theme::ACCENT));
                }

                let mut left = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(radio_dot);
                if opt_idx < 9 {
                    left = left.child(components::keycap(format!("{}", opt_idx + 1)));
                }
                left = left.child(
                    components::text(
                        theme::size::CHROME + bump,
                        if active { theme::INK } else { theme::BODY },
                        opt.label.clone(),
                    )
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    }),
                );

                let mut row = div()
                    .id(SharedString::from(format!(
                        "decision-opt-{req_id}-{}",
                        opt.option_key
                    )))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(38.0))
                    .px(px(12.0))
                    .rounded(px(7.0))
                    .bg(if active {
                        theme::ON_PRIMARY.alpha(0.05)
                    } else {
                        theme::ON_PRIMARY.alpha(0.0)
                    })
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(if active {
                            theme::ON_PRIMARY.alpha(0.07)
                        } else {
                            theme::ON_PRIMARY.alpha(0.03)
                        })
                    })
                    .child(left)
                    // Selecting a radio row updates choice only; explicit Send answer submits.
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let ui = cx.default_global::<NeedsYouUiState>();
                        ui.chosen_options
                            .insert(req_id_opt.clone(), opt_key.clone());
                        input_to_clear.update(cx, |i, cx| i.clear(cx));
                        cx.notify();
                    }));

                if opt.recommended {
                    row = row.child(
                        components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::ACCENT,
                            "Recommended",
                        )
                        .font_weight(FontWeight::MEDIUM),
                    );
                }
                row
            }));

    let custom_input_box = div()
        .id(SharedString::from(format!("decision-custom-{req_id}")))
        .flex()
        .flex_row()
        .items_center()
        .min_h(px(36.0))
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(theme::BG)
        .border_1()
        .border_color(if custom_text.is_empty() {
            theme::hairline_rgba()
        } else {
            theme::LINE.hsla()
        })
        .hover(|s| s.border_color(theme::CARD_EDGE))
        .child(div().flex_1().min_w_0().child(custom_input_entity.clone()));

    let submit_req_id = req_id.clone();
    let submit_option = chosen_key.clone();
    let submit_custom = custom_text.clone();
    let input_for_submit = custom_input_entity.clone();

    let send_btn = if !can_submit {
        components::disabled_cta(
            SharedString::from(format!("decision-send-{req_id}")),
            "Send answer",
            "Select an option or enter a custom answer",
        )
        .into_any_element()
    } else {
        let send_fg = if use_primary {
            theme::ON_PRIMARY
        } else {
            theme::BODY
        };
        let mut btn = div()
            .id(SharedString::from(format!("decision-send-{req_id}")))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .h(px(30.0))
            .px(px(14.0))
            .rounded(px(7.0))
            .font_family(theme::FONT_SANS)
            .text_size(theme::type_px(theme::size::CHROME, bump))
            .font_weight(FontWeight::MEDIUM)
            .text_color(send_fg)
            .cursor_pointer()
            .child(components::icon("arrow-up", 13.0, send_fg))
            .child("Send answer");
        btn = if use_primary {
            btn.bg(theme::PRIMARY)
        } else {
            btn.bg(theme::RAISED)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .hover(|s| s.border_color(theme::HOVER_EDGE))
        };
        btn.on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            let env_id = s.snapshot.environment_id.clone();
            if let Some(answer) = build_decision_answer(&submit_option, &submit_custom, &env_id) {
                s.answer_request(&submit_req_id, answer, cx);
                input_for_submit.update(cx, |i, cx| i.clear(cx));
            }
        }))
        .into_any_element()
    };

    let mut footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .pt(px(2.0));
    if source.can_switch_back {
        footer = footer.child(render_switch_back_button(
            &source.agent_id,
            format!("decision-failback-{req_id}"),
            cx,
        ));
    } else {
        footer = footer.child(div());
    }
    footer = footer.child(send_btn);

    let content = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(16.0))
        .child(card_header)
        .child(
            components::text(
                theme::size::HEADING + bump,
                theme::INK,
                decision.question.clone(),
            )
            .font_weight(FontWeight::SEMIBOLD),
        )
        .child(options_col)
        .child(custom_input_box)
        .child(footer);

    let card = div()
        .flex()
        .flex_row()
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if focused {
            theme::FOCUS.hsla()
        } else {
            theme::hairline_rgba()
        })
        .overflow_hidden()
        .child(div().w(px(2.0)).flex_none().bg(theme::NEEDS_YOU_DOT))
        .child(content);

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(source_heading)
        .child(card)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_approval_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    approval: &v1::ApprovalBody,
    use_primary: bool,
    focused: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = resolve_source_info(session, req);
    let cmd_open = cx
        .try_global::<NeedsYouUiState>()
        .is_some_and(|s| s.expanded_commands.contains(&req_id));

    let kind_label = match approval
        .kind
        .and_then(|k| v1::ApprovalKind::try_from(k).ok())
    {
        Some(v1::ApprovalKind::Command) => "Needs approval",
        _ => "Tool approval",
    };

    let detail_id = approval
        .detail_ref
        .as_ref()
        .map(|r| r.id.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let review_id = req_id.clone();
    let approve_id = req_id.clone();
    let reject_id = req_id.clone();

    let review_btn = div()
        .id(SharedString::from(format!("approval-review-{req_id}")))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::hairline_rgba())
        .font_family(theme::FONT_SANS)
        .text_size(theme::type_px(theme::size::CHROME, bump))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::BODY)
        .cursor_pointer()
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .child(components::icon("list-checks", 13.0, theme::MUTED))
        .child(if cmd_open {
            "Hide details"
        } else {
            "Review command"
        })
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            let ui = cx.default_global::<NeedsYouUiState>();
            if !ui.expanded_commands.remove(&review_id) {
                ui.expanded_commands.insert(review_id.clone());
            }
            cx.notify();
        }));

    let approve_btn = if use_primary {
        components::primary_button(
            SharedString::from(format!("approval-approve-{req_id}")),
            "Allow",
        )
    } else {
        components::secondary_button(
            SharedString::from(format!("approval-approve-{req_id}")),
            "Allow",
        )
    }
    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
        s.answer_request(
            &approve_id,
            v1::RequestAnswer {
                answer: Some(v1::request_answer::Answer::Approval(
                    v1::ApprovalDecision::AllowOnce as i32,
                )),
            },
            cx,
        );
    }));

    let source_link = render_agent_source_link(
        &source,
        format!("approval-source-{req_id}"),
        false,
        bump,
        cx,
    );

    let mut meta_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(source_link);
    if let Some(ref id) = detail_id {
        meta_row = meta_row.child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            id.clone(),
        ));
    }

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if focused {
            theme::FOCUS.hsla()
        } else {
            theme::hairline_rgba()
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(components::role_tile(&source.role_key))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    components::text(
                                        theme::size::CHROME_SMALL + bump,
                                        theme::NEEDS_YOU_DOT,
                                        kind_label,
                                    )
                                    .font_weight(FontWeight::MEDIUM),
                                )
                                .child(
                                    components::text(
                                        theme::size::NODE_TITLE + bump,
                                        theme::INK,
                                        approval.summary.clone(),
                                    )
                                    .font_weight(FontWeight::SEMIBOLD),
                                )
                                .child(meta_row),
                        ),
                )
                .child(review_btn),
        );

    if cmd_open {
        let preview_box = match approval_preview_lines(approval) {
            Some(lines) => {
                let mut box_div = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(theme::BG)
                    .border_1()
                    .border_color(theme::hairline_rgba());
                for (text, is_cmd) in lines {
                    box_div = box_div.child(components::mono(
                        theme::size::MONO_LOG + bump,
                        if is_cmd { theme::INK } else { theme::MUTED },
                        text,
                    ));
                }
                box_div
            }
            None => div()
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::hairline_rgba())
                .child(components::metadata(
                    theme::size::CHROME_SMALL + bump,
                    "No command preview attached by runner",
                )),
        };
        card = card.child(preview_box);
    }

    let mut right_actions = div().flex().flex_row().items_center().gap(px(6.0));
    if source.can_switch_back {
        right_actions = right_actions.child(render_switch_back_button(
            &source.agent_id,
            format!("approval-failback-{req_id}"),
            cx,
        ));
    }
    right_actions = right_actions.child(approve_btn);

    card.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                components::danger_button(
                    SharedString::from(format!("approval-reject-{req_id}")),
                    "Reject",
                )
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.answer_request(
                        &reject_id,
                        v1::RequestAnswer {
                            answer: Some(v1::request_answer::Answer::Approval(
                                v1::ApprovalDecision::Deny as i32,
                            )),
                        },
                        cx,
                    );
                })),
            )
            .child(right_actions),
    )
    .into_any_element()
}

fn render_failed_ci_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    ci: &v1::FailedCiBody,
    use_primary: bool,
    focused: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let pr_id = &ci.pr_id;
    let check_name = &ci.check_name;
    let (location, excerpt) = failed_ci_display(ci);

    let pr_label = if pr_id == PR_92 {
        "Beacon PR #92".to_owned()
    } else if let Some(pr) = session.snapshot.prs.get(pr_id) {
        format!("{} #{}", pr.repo_id, pr.number)
    } else {
        format!("PR {pr_id}")
    };
    let source = resolve_source_info(session, req);

    let assign_req = req_id.clone();
    let defer_req = req_id.clone();

    let assign_btn = if use_primary {
        components::primary_button(
            SharedString::from(format!("ci-assign-lead-{req_id}")),
            "Assign to lead",
        )
    } else {
        components::secondary_button(
            SharedString::from(format!("ci-assign-lead-{req_id}")),
            "Assign to lead",
        )
    }
    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
        s.answer_request(
            &assign_req,
            v1::RequestAnswer {
                answer: Some(v1::request_answer::Answer::OptionKey(
                    "assign-lead".to_owned(),
                )),
            },
            cx,
        );
    }));

    let mut left_meta = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(components::icon(
            AgentState::Failed.icon_name(),
            14.0,
            AgentState::Failed.color(),
        ))
        .child(
            components::text(
                theme::size::CHROME_SMALL + bump,
                AgentState::Failed.color(),
                "Failed CI",
            )
            .font_weight(FontWeight::MEDIUM),
        )
        .child(
            components::text(theme::size::CHROME + bump, theme::BODY, pr_label)
                .font_weight(FontWeight::MEDIUM),
        );
    if source.resolvable || source.thread_title.is_some() {
        left_meta = left_meta.child(render_agent_source_link(
            &source,
            format!("ci-source-{req_id}"),
            true,
            bump,
            cx,
        ));
    }

    let mut header_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(left_meta);
    if let Some(loc) = location {
        header_row = header_row.child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            loc.to_owned(),
        ));
    }

    let excerpt_box = match excerpt {
        Some(text) => div()
            .p(px(10.0))
            .rounded(px(6.0))
            .bg(theme::BG)
            .border_1()
            .border_color(theme::hairline_rgba())
            .child(components::mono(
                theme::size::MONO_LOG + bump,
                theme::BODY,
                text.to_owned(),
            )),
        None => div()
            .p(px(10.0))
            .rounded(px(6.0))
            .bg(theme::BG)
            .border_1()
            .border_color(theme::hairline_rgba())
            .child(components::metadata(
                theme::size::CHROME_SMALL + bump,
                "No failure excerpt attached by runner",
            )),
    };

    let card = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if focused {
            theme::FOCUS.hsla()
        } else {
            theme::hairline_rgba()
        })
        .child(header_row)
        .child(
            components::mono(
                theme::size::CONVERSATION + bump,
                theme::INK,
                check_name.to_owned(),
            )
            .font_weight(FontWeight::SEMIBOLD),
        )
        .child(excerpt_box);

    let mut right_actions = div().flex().flex_row().items_center().gap(px(6.0));
    if source.can_switch_back {
        right_actions = right_actions.child(render_switch_back_button(
            &source.agent_id,
            format!("ci-failback-{req_id}"),
            cx,
        ));
    }
    right_actions = right_actions
        .child(
            components::secondary_button(SharedString::from(format!("ci-defer-{req_id}")), "Defer")
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.answer_request(
                        &defer_req,
                        v1::RequestAnswer {
                            answer: Some(v1::request_answer::Answer::OptionKey("defer".to_owned())),
                        },
                        cx,
                    );
                })),
        )
        .child(assign_btn);

    card.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                components::secondary_button(
                    SharedString::from(format!("ci-open-logs-{req_id}")),
                    "Open CI logs",
                )
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.active_details = DetailsSubView::Log;
                    s.set_tab(PanelTab::Details, cx);
                })),
            )
            .child(right_actions),
    )
    .into_any_element()
}

fn render_grant_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    grant: &v1::GrantBody,
    focused: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = resolve_source_info(session, req);
    let approve_id = req_id.clone();
    let reject_id = req_id.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if focused {
            theme::FOCUS.hsla()
        } else {
            theme::hairline_rgba()
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(render_agent_source_link(
                    &source,
                    format!("grant-source-{req_id}"),
                    true,
                    bump,
                    cx,
                ))
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::BODY,
                    format!("Grant {} paths in {}", grant.path_count, grant.repo_id),
                )),
        )
        .child(components::text(
            theme::size::CHROME + bump,
            theme::MUTED,
            grant.reason.clone(),
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    components::danger_button(
                        SharedString::from(format!("grant-deny-{req_id}")),
                        "Deny",
                    )
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.answer_request(
                            &reject_id,
                            v1::RequestAnswer {
                                answer: Some(v1::request_answer::Answer::Approval(
                                    v1::ApprovalDecision::Deny as i32,
                                )),
                            },
                            cx,
                        );
                    })),
                )
                .child(
                    components::secondary_button(
                        SharedString::from(format!("grant-allow-{req_id}")),
                        "Grant files",
                    )
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.answer_request(
                            &approve_id,
                            v1::RequestAnswer {
                                answer: Some(v1::request_answer::Answer::Approval(
                                    v1::ApprovalDecision::AllowScope as i32,
                                )),
                            },
                            cx,
                        );
                    })),
                ),
        )
        .into_any_element()
}

fn render_escalation_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    esc: &v1::EscalationBody,
    focused: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = resolve_source_info(session, req);
    let ack_id = req_id.clone();

    let mut actions = div().flex().flex_row().items_center().gap(px(6.0));
    if source.can_switch_back {
        actions = actions.child(render_switch_back_button(
            &source.agent_id,
            format!("esc-failback-{req_id}"),
            cx,
        ));
    }
    actions = actions.child(
        components::secondary_button(
            SharedString::from(format!("esc-ack-{req_id}")),
            "Acknowledge",
        )
        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.answer_request(
                &ack_id,
                v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::OptionKey("ack".to_owned())),
                },
                cx,
            );
        })),
    );

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if focused {
            theme::FOCUS.hsla()
        } else {
            theme::hairline_rgba()
        })
        .child(render_agent_source_link(
            &source,
            format!("esc-source-{req_id}"),
            true,
            bump,
            cx,
        ))
        .child(
            components::text(
                theme::size::HEADING + bump,
                theme::INK,
                esc.question.clone(),
            )
            .font_weight(FontWeight::MEDIUM),
        )
        .child(div().flex().flex_row().justify_end().child(actions))
        .into_any_element()
}

fn render_failback_card(
    session: &DesktopSession,
    agent_id: &str,
    focused: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let route = resolve_agent_route_view(&session.snapshot, agent_id);
    let agent = session.agent(agent_id);
    let role_key = agent.map(|a| a.role_key.clone()).unwrap_or_default();
    let title = agent.map_or_else(|| agent_id.to_owned(), |a| a.title.clone());
    let thread_id = session.mission_id_for_agent(agent_id);
    let thread_title = session
        .snapshot
        .missions
        .get(&thread_id)
        .map(|m| m.title.clone())
        .filter(|t| !t.is_empty());
    let info = SourceInfo {
        agent_id: agent_id.to_owned(),
        title,
        detail: if role_key.is_empty() {
            "Agent".to_owned()
        } else {
            capitalize(&role_key)
        },
        role_key,
        thread_title,
        resolvable: session.resolve_agent_target(agent_id).is_some(),
        can_switch_back: true,
    };

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if focused {
            theme::FOCUS.hsla()
        } else {
            theme::hairline_rgba()
        })
        .child(render_agent_source_link(
            &info,
            format!("failback-source-{agent_id}"),
            true,
            bump,
            cx,
        ))
        .child(
            components::text(
                theme::size::NODE_TITLE + bump,
                theme::INK,
                format!("Running on fallback route ({})", route.display_full),
            )
            .font_weight(FontWeight::MEDIUM),
        )
        .child(components::metadata(
            theme::size::CHROME_SMALL + bump,
            "Primary route is available again. Switch back when ready.",
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .child(render_switch_back_button(
                    agent_id,
                    format!("failback-btn-{agent_id}"),
                    cx,
                )),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AssetSource;

    #[test]
    fn needs_you_icons_exist_in_assets() {
        let assets = crate::AkortAssets;
        for name in [
            "inbox",
            "check",
            "chevron-right",
            "arrow-up",
            "list-checks",
            "rotate-ccw",
            "ban",
            AgentState::NeedsYou.icon_name(),
            AgentState::Failed.icon_name(),
        ] {
            let path = components::icon_path(name);
            assert!(
                assets.load(&path).unwrap().is_some(),
                "missing needs_you icon: {path}"
            );
        }
    }

    #[test]
    fn matches_filter_routes_request_kinds() {
        let blocking_decision = v1::OwnerRequest {
            blocking: true,
            body: Some(v1::owner_request::Body::Decision(
                v1::DecisionBody::default(),
            )),
            ..Default::default()
        };
        let approval = v1::OwnerRequest {
            blocking: false,
            body: Some(v1::owner_request::Body::Approval(
                v1::ApprovalBody::default(),
            )),
            ..Default::default()
        };
        let ci = v1::OwnerRequest {
            blocking: false,
            body: Some(v1::owner_request::Body::FailedCi(
                v1::FailedCiBody::default(),
            )),
            ..Default::default()
        };

        assert!(matches_filter(&blocking_decision, InboxFilter::All));
        assert!(matches_filter(&blocking_decision, InboxFilter::Blocking));
        assert!(!matches_filter(&blocking_decision, InboxFilter::Approvals));

        assert!(matches_filter(&approval, InboxFilter::Approvals));
        assert!(!matches_filter(&approval, InboxFilter::Blocking));

        assert!(matches_filter(&ci, InboxFilter::Ci));
        assert!(!matches_filter(&ci, InboxFilter::Approvals));
    }

    #[test]
    fn approval_preview_never_fabricates_when_absent() {
        let empty = v1::ApprovalBody {
            summary: "Run snapshot".to_owned(),
            ..Default::default()
        };
        assert_eq!(approval_preview_lines(&empty), None);

        let populated = v1::ApprovalBody {
            summary: "Run snapshot".to_owned(),
            command_preview: Some("cargo test -p atlas".to_owned()),
            payload_preview: Some("{\"head\":\"abc123\"}".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            approval_preview_lines(&populated),
            Some(vec![
                ("cargo test -p atlas".to_owned(), true),
                ("{\"head\":\"abc123\"}".to_owned(), false),
            ])
        );
    }

    #[test]
    fn failed_ci_never_fabricates_location_or_excerpt() {
        let empty = v1::FailedCiBody {
            pr_id: "pr-92".to_owned(),
            check_name: "usage_export_day".to_owned(),
            ..Default::default()
        };
        assert_eq!(failed_ci_display(&empty), (None, None));

        let populated = v1::FailedCiBody {
            pr_id: "pr-92".to_owned(),
            check_name: "usage_export_day".to_owned(),
            location: Some("src/export.rs:216".to_owned()),
            excerpt: Some("day boundary mismatch".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            failed_ci_display(&populated),
            (Some("src/export.rs:216"), Some("day boundary mismatch"))
        );
    }

    #[test]
    fn decision_answer_never_submits_empty_phantom_text() {
        assert_eq!(build_decision_answer("", "   ", "env-1"), None);
        let custom = build_decision_answer("opt-a", "Every 10s", "env-1").unwrap();
        assert!(matches!(
            custom.answer,
            Some(v1::request_answer::Answer::CustomRef(ref r)) if r.id == "Every 10s"
        ));
        let opt = build_decision_answer("opt-a", "  ", "env-1").unwrap();
        assert!(matches!(
            opt.answer,
            Some(v1::request_answer::Answer::OptionKey(ref k)) if k == "opt-a"
        ));
    }

    #[test]
    fn keyboard_navigation_and_digit_mapping_are_clamped() {
        assert_eq!(step_card_index(0, -1, 3), 0);
        assert_eq!(step_card_index(0, 1, 3), 1);
        assert_eq!(step_card_index(2, 1, 3), 2);
        assert_eq!(step_card_index(5, 0, 0), 0);
        assert_eq!(digit_key_to_option_index("1"), Some(0));
        assert_eq!(digit_key_to_option_index("9"), Some(8));
        assert_eq!(digit_key_to_option_index("0"), None);
        assert_eq!(digit_key_to_option_index("j"), None);
    }
}
