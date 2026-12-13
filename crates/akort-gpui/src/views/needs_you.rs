//! Needs you: cross-mission inbox, blocking first, explicit Send answer and approvals.

use std::collections::{HashMap, HashSet};

use akort_client::shadow::atlas::{AGENT_LOCATION_STREAM, PR_92};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Global, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, PANEL_TOOLBAR_H};
use crate::session::{DesktopSession, DetailsSubView, PanelTab};
use crate::theme::{self, AgentState};
use crate::v1;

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
    select_mode: bool,
    selected_ids: HashSet<String>,
    chosen_options: HashMap<String, String>,
    custom_answers: HashMap<String, String>,
    expanded_commands: HashSet<String>,
    beacon_ci_logs_open: bool,
}

impl Global for NeedsYouUiState {}

fn request_id(req: &v1::OwnerRequest) -> String {
    req.r#ref
        .as_ref()
        .map_or_else(String::new, |r| r.id.clone())
}

fn source_label(session: &DesktopSession, req: &v1::OwnerRequest) -> String {
    let agent = session.agent(&req.source_id);
    let title = agent.map_or(req.source_id.as_str(), |a| a.title.as_str());
    let detail = if let Some(a) = agent {
        if a.execution_environment_id == "env-studio" {
            "Studio".to_owned()
        } else {
            capitalize(&a.role_key)
        }
    } else {
        "Agent".to_owned()
    };
    format!("{title} · {detail}")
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

/// Fills `layout.panel` (36px context bar + cross-mission request inbox).
pub fn render_needs_you(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let open = session.snapshot.open_requests();
    let total_count = open.len();
    let blocking_count = open.iter().filter(|r| r.blocking).count();

    let (filter, select_mode, selected_count) = cx
        .try_global::<NeedsYouUiState>()
        .map(|s| (s.filter, s.select_mode, s.selected_ids.len()))
        .unwrap_or_default();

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
                .gap(px(10.0))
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
                        .children(InboxFilter::ALL.into_iter().map(|tab| {
                            let active = filter == tab;
                            components::pill_chip(tab.label(), active)
                                .id(SharedString::from(format!("inbox-filter-{}", tab.label())))
                                .cursor_pointer()
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.default_global::<NeedsYouUiState>().filter = tab;
                                    cx.notify();
                                }))
                        })),
                ),
        )
        .child(
            div().flex().flex_row().items_center().gap(px(6.0)).child(
                components::secondary_button(
                    "inbox-batch-select",
                    if select_mode {
                        format!("Select ({selected_count})")
                    } else {
                        "Select".to_owned()
                    },
                )
                .h(px(26.0))
                .border_color(if select_mode {
                    theme::PRIMARY
                } else {
                    theme::CARD_EDGE
                })
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    let ui = cx.default_global::<NeedsYouUiState>();
                    ui.select_mode = !ui.select_mode;
                    if !ui.select_mode {
                        ui.selected_ids.clear();
                    }
                    cx.notify();
                })),
            ),
        );

    let filtered: Vec<&v1::OwnerRequest> = open
        .iter()
        .copied()
        .filter(|r| matches_filter(r, filter))
        .collect();

    let body = if filtered.is_empty() {
        render_empty_state(total_count == 0, filter, bump, cx)
    } else {
        let mut primary_used = false;
        let mut cards = div()
            .id("needs-you-scroll")
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(14.0))
            .overflow_y_scroll();

        for req in filtered {
            match &req.body {
                Some(v1::owner_request::Body::Decision(decision)) => {
                    let use_primary = !primary_used;
                    primary_used = true;
                    cards = cards.child(render_decision_card(
                        session,
                        req,
                        decision,
                        use_primary,
                        select_mode,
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
                        select_mode,
                        bump,
                        cx,
                    ));
                }
                Some(v1::owner_request::Body::FailedCi(ci)) => {
                    let use_primary = !primary_used;
                    primary_used = true;
                    cards = cards.child(render_failed_ci_card(
                        Some(request_id(req)),
                        &ci.pr_id,
                        &ci.check_name,
                        "src/export.rs:216",
                        use_primary,
                        select_mode,
                        bump,
                        cx,
                    ));
                }
                Some(v1::owner_request::Body::Grant(grant)) => {
                    cards = cards.child(render_grant_card(session, req, grant, bump, cx));
                }
                Some(v1::owner_request::Body::Escalation(esc)) => {
                    cards = cards.child(render_escalation_card(session, req, esc, bump, cx));
                }
                None => {}
            }
        }

        cards.into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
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
                .text_size(theme::type_px(theme::size::HEADING, bump))
                .text_color(AgentState::Running.color())
                .child("✓"),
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
                    cx.default_global::<NeedsYouUiState>().filter = InboxFilter::All;
                    cx.notify();
                },
            )),
        );
    }
    box_el.into_any_element()
}

fn batch_checkbox(
    id: &str,
    checked: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let key = id.to_owned();
    div()
        .id(SharedString::from(format!("inbox-sel-{id}")))
        .flex()
        .items_center()
        .justify_center()
        .size(px(18.0))
        .rounded(px(4.0))
        .bg(if checked { theme::PRIMARY } else { theme::BG })
        .border_1()
        .border_color(if checked {
            theme::PRIMARY
        } else {
            theme::INPUT_EDGE
        })
        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
        .text_color(theme::ON_PRIMARY)
        .cursor_pointer()
        .child(if checked { "✓" } else { "" })
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            let ui = cx.default_global::<NeedsYouUiState>();
            if !ui.selected_ids.remove(&key) {
                ui.selected_ids.insert(key.clone());
            }
            cx.notify();
        }))
        .into_any_element()
}

fn render_decision_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    decision: &v1::DecisionBody,
    use_primary: bool,
    select_mode: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = source_label(session, req);
    let default_opt = decision
        .options
        .iter()
        .find(|o| o.recommended)
        .or_else(|| decision.options.first())
        .map(|o| o.option_key.clone())
        .unwrap_or_default();

    let (chosen_key, custom_text, is_selected) = cx
        .try_global::<NeedsYouUiState>()
        .map(|s| {
            (
                s.chosen_options
                    .get(&req_id)
                    .cloned()
                    .unwrap_or_else(|| default_opt.clone()),
                s.custom_answers.get(&req_id).cloned().unwrap_or_default(),
                s.selected_ids.contains(&req_id),
            )
        })
        .unwrap_or_else(|| (default_opt.clone(), String::new(), false));

    let mut header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0));
    let mut left_meta = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(components::status_badge(AgentState::NeedsYou))
        .child(
            components::text(theme::size::CHROME + bump, theme::BODY, source)
                .font_weight(FontWeight::MEDIUM),
        );
    if select_mode {
        left_meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(batch_checkbox(&req_id, is_selected, bump, cx))
            .child(left_meta);
    }
    header = header.child(left_meta);
    if req.blocking {
        header = header.child(
            div()
                .flex()
                .items_center()
                .h(px(20.0))
                .px(px(7.0))
                .rounded(px(5.0))
                .bg(theme::STATUS_WARN)
                .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                .text_color(AgentState::NeedsYou.color())
                .child("Blocking"),
        );
    }

    let options_col = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(decision.options.iter().map(|opt| {
            let active = chosen_key == opt.option_key && custom_text.is_empty();
            let req_id_opt = req_id.clone();
            let opt_key = opt.option_key.clone();
            let radio_dot = div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(16.0))
                .rounded_full()
                .border_1()
                .border_color(if active {
                    theme::FOCUS
                } else {
                    theme::INPUT_EDGE
                })
                .bg(theme::BG)
                .child(div().size(px(8.0)).rounded_full().bg(if active {
                    theme::PRIMARY
                } else {
                    theme::BG
                }));
            let mut row = div()
                .id(SharedString::from(format!(
                    "decision-opt-{req_id}-{}",
                    opt.option_key
                )))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(36.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(if active { theme::RAISED } else { theme::TILE })
                .border_1()
                .border_color(if active {
                    theme::FOCUS
                } else {
                    theme::CARD_EDGE
                })
                .cursor_pointer()
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(radio_dot)
                        .child(
                            components::text(
                                theme::size::CHROME + bump,
                                theme::INK,
                                opt.label.clone(),
                            )
                            .font_weight(FontWeight::MEDIUM),
                        ),
                )
                // Selecting a radio row updates choice only; explicit Send answer submits.
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let ui = cx.default_global::<NeedsYouUiState>();
                    ui.chosen_options
                        .insert(req_id_opt.clone(), opt_key.clone());
                    ui.custom_answers.remove(&req_id_opt);
                    cx.notify();
                }));
            if opt.recommended {
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(20.0))
                        .px(px(7.0))
                        .rounded(px(5.0))
                        .bg(theme::STATUS_POSITIVE)
                        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                        .text_color(AgentState::Running.color())
                        .child("Recommended"),
                );
            }
            row
        }));

    let custom_req_id = req_id.clone();
    let custom_input = div()
        .id(SharedString::from(format!("decision-custom-{req_id}")))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(34.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(theme::BG)
        .border_1()
        .border_color(theme::INPUT_EDGE)
        .cursor_pointer()
        .child(components::text(
            theme::size::CHROME + bump,
            if custom_text.is_empty() {
                theme::TERTIARY
            } else {
                theme::INK
            },
            if custom_text.is_empty() {
                "Or write a custom answer…".to_owned()
            } else {
                custom_text.clone()
            },
        ))
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            let ui = cx.default_global::<NeedsYouUiState>();
            let entry = ui.custom_answers.entry(custom_req_id.clone()).or_default();
            if entry.is_empty() {
                *entry = "Every 10s while courier is moving".to_owned();
            } else {
                entry.clear();
            }
            cx.notify();
        }));

    let submit_req_id = req_id.clone();
    let submit_option = chosen_key.clone();
    let submit_custom = custom_text.clone();
    let send_btn = if use_primary {
        components::primary_button(
            SharedString::from(format!("decision-send-{req_id}")),
            "Send answer",
        )
    } else {
        components::secondary_button(
            SharedString::from(format!("decision-send-{req_id}")),
            "Send answer",
        )
    }
    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
        let answer = if submit_custom.is_empty() {
            v1::RequestAnswer {
                answer: Some(v1::request_answer::Answer::OptionKey(submit_option.clone())),
            }
        } else {
            v1::RequestAnswer {
                answer: Some(v1::request_answer::Answer::CustomRef(v1::Ref {
                    kind: "custom_answer".to_owned(),
                    id: submit_custom.clone(),
                    revision: 1,
                    environment_id: s.snapshot.environment_id.clone(),
                })),
            }
        };
        s.answer_request(&submit_req_id, answer, cx);
    }));

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .pt(px(2.0))
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            theme::TERTIARY,
            "Choice requires explicit Send answer",
        ))
        .child(send_btn);

    let is_location_stream = req.source_id == AGENT_LOCATION_STREAM;
    let mission_context = if is_location_stream {
        "Atlas · Live courier tracking · Spec 2/3".to_owned()
    } else {
        session
            .active_mission()
            .map_or_else(|| "Atlas".to_owned(), |m| format!("Atlas · {}", m.title))
    };
    let blocking_consequence = if is_location_stream {
        Some("Blocks Client lead and Map view refresh cadence until answered")
    } else if req.blocking {
        Some("Blocks downstream mission lanes until answered")
    } else {
        None
    };

    let mut content = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .child(header)
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            mission_context,
        ))
        .child(
            components::text(
                theme::size::HEADING + bump,
                theme::INK,
                decision.question.clone(),
            )
            .font_weight(FontWeight::SEMIBOLD),
        );

    if let Some(consequence) = blocking_consequence {
        content = content.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(theme::STATUS_WARN)
                .border_1()
                .border_color(theme::LINE)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    AgentState::NeedsYou.color(),
                    AgentState::NeedsYou.symbol(),
                ))
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::BODY,
                    consequence,
                )),
        );
    }

    content = content.child(options_col).child(custom_input).child(footer);

    div()
        .flex()
        .flex_row()
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(
            div()
                .w(px(3.0))
                .flex_none()
                .bg(AgentState::NeedsYou.color()),
        )
        .child(content)
        .into_any_element()
}

fn render_approval_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    approval: &v1::ApprovalBody,
    use_primary: bool,
    select_mode: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = source_label(session, req);
    let (cmd_open, is_selected) = cx
        .try_global::<NeedsYouUiState>()
        .map(|s| {
            (
                s.expanded_commands.contains(&req_id),
                s.selected_ids.contains(&req_id),
            )
        })
        .unwrap_or_default();

    let kind_label = match approval
        .kind
        .and_then(|k| v1::ApprovalKind::try_from(k).ok())
    {
        Some(v1::ApprovalKind::Command) => "Command approval",
        _ => "Tool approval",
    };

    let detail_id = approval
        .detail_ref
        .as_ref()
        .map_or("tool-map-snapshot", |r| r.id.as_str())
        .to_owned();

    let review_id = req_id.clone();
    let approve_id = req_id.clone();
    let reject_id = req_id.clone();

    let approve_btn = if use_primary {
        components::primary_button(
            SharedString::from(format!("approval-approve-{req_id}")),
            "Approve",
        )
    } else {
        components::secondary_button(
            SharedString::from(format!("approval-approve-{req_id}")),
            "Approve",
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

    let mut left_meta = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(20.0))
                .px(px(7.0))
                .rounded(px(5.0))
                .bg(theme::STATUS_BLUE)
                .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                .text_color(AgentState::Waiting.color())
                .child(kind_label),
        )
        .child(
            components::text(theme::size::CHROME + bump, theme::BODY, source)
                .font_weight(FontWeight::MEDIUM),
        );
    if select_mode {
        left_meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(batch_checkbox(&req_id, is_selected, bump, cx))
            .child(left_meta);
    }

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(left_meta)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    detail_id.clone(),
                )),
        )
        .child(
            components::text(
                theme::size::HEADING + bump,
                theme::INK,
                approval.summary.clone(),
            )
            .font_weight(FontWeight::SEMIBOLD),
        );

    if cmd_open {
        card = card.child(
            div()
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::LINE)
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::BODY,
                    format!(
                        "$ akort-replay --capture-map-snapshots --ref {detail_id} --head b21a4dc"
                    ),
                )),
        );
    }

    card.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                components::secondary_button(
                    SharedString::from(format!("approval-review-{req_id}")),
                    if cmd_open {
                        "Hide command"
                    } else {
                        "Review command"
                    },
                )
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let ui = cx.default_global::<NeedsYouUiState>();
                    if !ui.expanded_commands.remove(&review_id) {
                        ui.expanded_commands.insert(review_id.clone());
                    }
                    cx.notify();
                })),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        components::danger_button(
                            SharedString::from(format!("approval-reject-{req_id}")),
                            "Reject",
                        )
                        .on_click(cx.listener(
                            move |s, _: &ClickEvent, _, cx| {
                                s.answer_request(
                                    &reject_id,
                                    v1::RequestAnswer {
                                        answer: Some(v1::request_answer::Answer::Approval(
                                            v1::ApprovalDecision::Deny as i32,
                                        )),
                                    },
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(approve_btn),
            ),
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_failed_ci_card(
    live_req_id: Option<String>,
    pr_id: &str,
    check_name: &str,
    location: &str,
    use_primary: bool,
    select_mode: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let card_key = live_req_id.clone().unwrap_or_else(|| format!("ci-{pr_id}"));
    let (logs_open, is_selected) = cx
        .try_global::<NeedsYouUiState>()
        .map(|s| (s.beacon_ci_logs_open, s.selected_ids.contains(&card_key)))
        .unwrap_or_default();

    let pr_label = if pr_id == PR_92 {
        "Beacon PR #92".to_owned()
    } else {
        format!("PR {pr_id}")
    };

    let assign_req = live_req_id.clone();
    let defer_req = live_req_id;

    let assign_btn = if use_primary {
        components::primary_button("ci-assign-lead", "Assign to lead")
    } else {
        components::secondary_button("ci-assign-lead", "Assign to lead")
    }
    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
        if let Some(req_id) = &assign_req {
            s.answer_request(
                req_id,
                v1::RequestAnswer {
                    answer: Some(v1::request_answer::Answer::OptionKey(
                        "assign-lead".to_owned(),
                    )),
                },
                cx,
            );
        }
    }));

    let mut left_meta = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(20.0))
                .px(px(7.0))
                .rounded(px(5.0))
                .bg(theme::STATUS_RED)
                .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                .text_color(AgentState::Failed.color())
                .child("Failed CI"),
        )
        .child(
            components::text(theme::size::CHROME + bump, theme::BODY, pr_label)
                .font_weight(FontWeight::MEDIUM),
        );
    if select_mode {
        left_meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(batch_checkbox(&card_key, is_selected, bump, cx))
            .child(left_meta);
    }

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(left_meta)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    location.to_owned(),
                )),
        )
        .child(
            components::mono(
                theme::size::CONVERSATION + bump,
                theme::INK,
                check_name.to_owned(),
            )
            .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            div()
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::LINE)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::DANGER,
                    format!("thread '{check_name}' panicked at {location}:"),
                ))
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::BODY,
                    "assertion `left == right` failed: local day boundary crossed UTC midnight",
                )),
        );

    if logs_open {
        card = card.child(
            div()
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::LINE)
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::MUTED,
                    "  left: \"2026-12-05\"\n  right: \"2026-12-04\"\n  hint: preserve environment offset in UsageExporter::bucket_day",
                )),
        );
    }

    card.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                components::secondary_button("ci-open-logs", "Open CI logs").on_click(cx.listener(
                    |s, _: &ClickEvent, _, cx| {
                        let ui = cx.default_global::<NeedsYouUiState>();
                        ui.beacon_ci_logs_open = !ui.beacon_ci_logs_open;
                        s.active_details = DetailsSubView::Log;
                        s.set_tab(PanelTab::Details, cx);
                    },
                )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        components::secondary_button("ci-defer", "Defer").on_click(cx.listener(
                            move |s, _: &ClickEvent, _, cx| {
                                if let Some(req_id) = &defer_req {
                                    s.answer_request(
                                        req_id,
                                        v1::RequestAnswer {
                                            answer: Some(v1::request_answer::Answer::OptionKey(
                                                "defer".to_owned(),
                                            )),
                                        },
                                        cx,
                                    );
                                }
                            },
                        )),
                    )
                    .child(assign_btn),
            ),
    )
    .into_any_element()
}

fn render_grant_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    grant: &v1::GrantBody,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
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
        .border_color(theme::CARD_EDGE)
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            format!(
                "{} · Grant {} paths in {}",
                source_label(session, req),
                grant.path_count,
                grant.repo_id
            ),
        ))
        .child(components::text(
            theme::size::CHROME + bump,
            theme::MUTED,
            grant.reason.clone(),
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(6.0))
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
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let ack_id = req_id.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            source_label(session, req),
        ))
        .child(
            components::text(
                theme::size::HEADING + bump,
                theme::INK,
                esc.question.clone(),
            )
            .font_weight(FontWeight::MEDIUM),
        )
        .child(
            div().flex().flex_row().justify_end().child(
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
            ),
        )
        .into_any_element()
}
