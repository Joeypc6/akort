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
    chosen_options: HashMap<String, String>,
    custom_answers: HashMap<String, String>,
    expanded_commands: HashSet<String>,
    beacon_ci_logs_open: bool,
}

impl Global for NeedsYouUiState {}

struct SourceInfo {
    agent_id: String,
    title: String,
    detail: String,
    role_key: String,
    resolvable: bool,
}

fn request_id(req: &v1::OwnerRequest) -> String {
    req.r#ref
        .as_ref()
        .map_or_else(String::new, |r| r.id.clone())
}

fn source_info(session: &DesktopSession, source_id: &str) -> SourceInfo {
    let agent = session.agent(source_id);
    let title = agent.map_or(source_id, |a| a.title.as_str()).to_owned();
    let (detail, role_key) = if let Some(a) = agent {
        let detail = if a.execution_environment_id == "env-studio" {
            "Studio".to_owned()
        } else {
            capitalize(&a.role_key)
        };
        (detail, a.role_key.clone())
    } else {
        ("Agent".to_owned(), String::new())
    };
    let resolvable = session.resolve_agent_target(source_id).is_some();
    SourceInfo {
        agent_id: source_id.to_owned(),
        title,
        detail,
        role_key,
        resolvable,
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

fn render_agent_source_link(
    info: &SourceInfo,
    element_id: impl Into<SharedString>,
    show_role_icon: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let label = format!("{} · {}", info.title, info.detail);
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
            s.open_agent_inline_by_id(&agent_id, cx);
        }))
        .into_any_element()
}

fn render_decision_source_heading(
    info: &SourceInfo,
    mission_context: String,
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
                    mission_context,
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
            s.open_agent_inline_by_id(&agent_id, cx);
        }))
        .into_any_element()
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

    let filter = cx
        .try_global::<NeedsYouUiState>()
        .map(|s| s.filter)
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
                .gap(px(8.0))
                .child(components::icon("inbox", 14.0, theme::MUTED))
                .child(
                    components::text(theme::size::CHROME + bump, theme::INK, count_label)
                        .font_weight(FontWeight::MEDIUM),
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
                            cx.default_global::<NeedsYouUiState>().filter = tab;
                            cx.notify();
                        }))
                })),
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
            .gap(px(14.0))
            .p(px(16.0))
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
                        Some(request_id(req)),
                        &ci.pr_id,
                        &ci.check_name,
                        "src/export.rs:216",
                        use_primary,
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
                    cx.default_global::<NeedsYouUiState>().filter = InboxFilter::All;
                    cx.notify();
                },
            )),
        );
    }
    box_el.into_any_element()
}

fn render_decision_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    decision: &v1::DecisionBody,
    use_primary: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = source_info(session, &req.source_id);
    let default_opt = decision
        .options
        .iter()
        .find(|o| o.recommended)
        .or_else(|| decision.options.first())
        .map(|o| o.option_key.clone())
        .unwrap_or_default();

    let (chosen_key, custom_text) = cx
        .try_global::<NeedsYouUiState>()
        .map(|s| {
            (
                s.chosen_options
                    .get(&req_id)
                    .cloned()
                    .unwrap_or_else(|| default_opt.clone()),
                s.custom_answers.get(&req_id).cloned().unwrap_or_default(),
            )
        })
        .unwrap_or_else(|| (default_opt.clone(), String::new()));

    let is_location_stream = req.source_id == AGENT_LOCATION_STREAM;
    let mission_context = if is_location_stream {
        "Atlas / Live courier tracking · Spec 2/3".to_owned()
    } else {
        session
            .active_mission()
            .map_or_else(|| "Atlas".to_owned(), |m| format!("Atlas / {}", m.title))
    };
    let blocking_consequence = if is_location_stream {
        Some("Blocks Client lead and Map view refresh cadence until answered")
    } else if req.blocking {
        Some("Blocks downstream mission lanes until answered")
    } else {
        None
    };

    let source_heading =
        render_decision_source_heading(&source, mission_context, &req_id, bump, cx);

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

    let options_col = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .children(decision.options.iter().map(|opt| {
            let active = chosen_key == opt.option_key && custom_text.is_empty();
            let req_id_opt = req_id.clone();
            let opt_key = opt.option_key.clone();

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
                radio_dot = radio_dot.child(div().size(px(6.0)).rounded_full().bg(theme::ACCENT));
            }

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
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(radio_dot)
                        .child(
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

    let custom_req_id = req_id.clone();
    let custom_input = div()
        .id(SharedString::from(format!("decision-custom-{req_id}")))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(36.0))
        .px(px(12.0))
        .rounded(px(7.0))
        .bg(theme::BG)
        .border_1()
        .border_color(if custom_text.is_empty() {
            theme::hairline_rgba()
        } else {
            theme::LINE.hsla()
        })
        .cursor_pointer()
        .hover(|s| s.border_color(theme::CARD_EDGE))
        .child(components::text(
            theme::size::CHROME + bump,
            if custom_text.is_empty() {
                theme::TERTIARY
            } else {
                theme::INK
            },
            if custom_text.is_empty() {
                "Write another answer...".to_owned()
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
    let send_fg = if use_primary {
        theme::ON_PRIMARY
    } else {
        theme::BODY
    };
    let mut send_btn = div()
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
    send_btn = if use_primary {
        send_btn.bg(theme::PRIMARY)
    } else {
        send_btn
            .bg(theme::RAISED)
            .border_1()
            .border_color(theme::CARD_EDGE)
            .hover(|s| s.border_color(theme::HOVER_EDGE))
    };
    let send_btn = send_btn.on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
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
        .justify_end()
        .pt(px(2.0))
        .child(send_btn);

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
        .child(custom_input)
        .child(footer);

    let card = div()
        .flex()
        .flex_row()
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::hairline_rgba())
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

fn render_approval_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    approval: &v1::ApprovalBody,
    use_primary: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let req_id = request_id(req);
    let source = source_info(session, &req.source_id);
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
        .map_or("tool-map-snapshot", |r| r.id.as_str())
        .to_owned();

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
            "Hide command"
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

    let source_link = render_agent_source_link(
        &source,
        format!("approval-source-{req_id}"),
        false,
        bump,
        cx,
    );

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::hairline_rgba())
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
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(source_link)
                                        .child(components::mono(
                                            theme::size::MONO_COUNTER + bump,
                                            theme::TERTIARY,
                                            detail_id.clone(),
                                        )),
                                ),
                        ),
                )
                .child(review_btn),
        );

    if cmd_open {
        card = card.child(
            div()
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::hairline_rgba())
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
            .justify_end()
            .gap(px(6.0))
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
            .child(approve_btn),
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_failed_ci_card(
    session: &DesktopSession,
    req: &v1::OwnerRequest,
    live_req_id: Option<String>,
    pr_id: &str,
    check_name: &str,
    location: &str,
    use_primary: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let logs_open = cx
        .try_global::<NeedsYouUiState>()
        .is_some_and(|s| s.beacon_ci_logs_open);

    let pr_label = if pr_id == PR_92 {
        "Beacon PR #92".to_owned()
    } else {
        format!("PR {pr_id}")
    };
    let source = source_info(session, &req.source_id);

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
    if source.resolvable {
        left_meta = left_meta.child(render_agent_source_link(
            &source,
            format!("ci-source-{pr_id}"),
            true,
            bump,
            cx,
        ));
    }

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::hairline_rgba())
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
                .border_color(theme::hairline_rgba())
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
                .border_color(theme::hairline_rgba())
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
    let source = source_info(session, &req.source_id);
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
        .border_color(theme::hairline_rgba())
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
    let source = source_info(session, &req.source_id);
    let ack_id = req_id.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::hairline_rgba())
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
}
