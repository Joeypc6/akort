//! Plan: DAG canvas, list, findings, land lane triage gate and file ownership.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use akort_client::Command;
use akort_client::shadow::atlas::{
    AGENT_MAP_VIEW, CHECK_REPLAY_KEEPS_MARKER, HEAD_248, MILESTONE_01, NODE_FALLBACK_MARKER,
    NODE_LOCATION_STREAM, NODE_MAP_VIEW, NODE_MOBILE_BUNDLE, NODE_POSITION_EVENT,
    NODE_REFRESH_INTERVAL, NODE_ROUTE_REPLAY, PR_248, STREAM_RS, THREAD_MAP_VIEW,
};
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    PathBuilder, SharedString, StatefulInteractiveElement, Styled, canvas, div, point, px,
    relative,
};

use crate::components;
use crate::layout::{self, LayoutRects};
use crate::perf::edge_curve;
use crate::session::{DesktopSession, PanelTab, PlanSubView, PrSubTab};
use crate::theme::{self, AgentState, Token};
use crate::v1;

const PLAN_REVISION: u64 = 12;
const CARD_H: f32 = 112.0;
const CANVAS_PAD_X: f32 = 16.0;
const CANVAS_COL_GAP: f32 = 22.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeStatus {
    Satisfied,
    Live,
    Waiting,
}

impl EdgeStatus {
    const fn color(self) -> Token {
        match self {
            Self::Satisfied => AgentState::Done.color(),
            Self::Live => AgentState::Running.color(),
            Self::Waiting => AgentState::Waiting.color(),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Satisfied => "Satisfied",
            Self::Live => "Live",
            Self::Waiting => "Waiting",
        }
    }
}

static MAP_VIEW_ASSIGNED: AtomicBool = AtomicBool::new(false);

const DAG_EDGES: [(&str, &str, EdgeStatus); 8] = [
    (NODE_POSITION_EVENT, NODE_MAP_VIEW, EdgeStatus::Satisfied),
    (
        NODE_POSITION_EVENT,
        NODE_LOCATION_STREAM,
        EdgeStatus::Satisfied,
    ),
    (
        NODE_REFRESH_INTERVAL,
        NODE_LOCATION_STREAM,
        EdgeStatus::Waiting,
    ),
    (
        NODE_REFRESH_INTERVAL,
        NODE_FALLBACK_MARKER,
        EdgeStatus::Waiting,
    ),
    (NODE_MAP_VIEW, NODE_MOBILE_BUNDLE, EdgeStatus::Live),
    (NODE_LOCATION_STREAM, NODE_FALLBACK_MARKER, EdgeStatus::Live),
    (NODE_MAP_VIEW, NODE_ROUTE_REPLAY, EdgeStatus::Live),
    (NODE_FALLBACK_MARKER, NODE_ROUTE_REPLAY, EdgeStatus::Waiting),
];

/// Fills `layout.panel` (36px toolbar + active Plan sub-view body).
pub fn render_plan(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let body = match session.plan_sub_view {
        PlanSubView::Canvas => render_canvas(session, layout, bump, cx),
        PlanSubView::List => render_list(session, bump, cx),
        PlanSubView::Findings => render_findings_view(session, bump, cx),
        PlanSubView::LandLane => render_land_lane_view(session, bump, cx),
        PlanSubView::Ownership => render_ownership_view(session, bump, cx),
    };
    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(render_toolbar(session, bump, cx))
        .child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(body))
        .into_any_element()
}

fn render_toolbar(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let node_count = session.snapshot.plan_nodes.len();
    let untriaged = total_untriaged(session);

    let tabs = [
        (PlanSubView::Canvas, "Canvas"),
        (PlanSubView::List, "List"),
        (PlanSubView::Findings, "Findings"),
        (PlanSubView::LandLane, "Land"),
    ];

    let mut switcher = div().flex().flex_row().items_center().gap(px(4.0));
    for (view, label) in tabs {
        let active = session.plan_sub_view == view;
        switcher = switcher.child(
            components::pill_chip(label, active)
                .id(("plan-subview", view as usize))
                .h(px(22.0))
                .px(px(8.0))
                .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                .cursor_pointer()
                .on_click(cx.listener(move |session, _, _, cx| {
                    session.plan_sub_view = view;
                    cx.notify();
                })),
        );
    }

    let follow_up_pill = div()
        .id("plan-toolbar-followups")
        .flex()
        .items_center()
        .h(px(22.0))
        .px(px(7.0))
        .rounded_full()
        .border_1()
        .cursor_pointer()
        .font_family(theme::FONT_MONO)
        .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
        .font_weight(FontWeight::SEMIBOLD)
        .bg(if untriaged > 0 {
            theme::STATUS_WARN
        } else {
            theme::STATUS_POSITIVE
        })
        .border_color(if untriaged > 0 {
            AgentState::NeedsYou.color()
        } else {
            AgentState::Running.color()
        })
        .text_color(if untriaged > 0 {
            AgentState::NeedsYou.color()
        } else {
            AgentState::Running.color()
        })
        .child(format!("Follow-ups {untriaged}"))
        .on_click(cx.listener(|session, _, _, cx| {
            session.plan_sub_view = PlanSubView::Findings;
            cx.notify();
        }));

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(layout::PANEL_TOOLBAR_H))
        .px(px(10.0))
        .gap(px(6.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::INK,
                        format!("Rev {PLAN_REVISION} · {node_count}"),
                    )
                    .font_weight(FontWeight::MEDIUM),
                )
                .child(switcher),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(follow_up_pill)
                .child(
                    toolbar_badge("Review delta", theme::PANEL, theme::BODY, bump)
                        .id("plan-toolbar-delta")
                        .cursor_pointer()
                        .on_click(cx.listener(|session, _, _, cx| {
                            session.plan_sub_view = PlanSubView::List;
                            cx.notify();
                        })),
                )
                .child(toolbar_badge(
                    "M01 · 18 verified",
                    theme::PANEL,
                    theme::TERTIARY,
                    bump,
                )),
        )
        .into_any_element()
}

fn toolbar_badge(label: impl Into<gpui::SharedString>, fill: Token, text: Token, bump: f32) -> Div {
    div()
        .flex()
        .items_center()
        .h(px(22.0))
        .px(px(7.0))
        .rounded_full()
        .bg(fill)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .font_family(theme::FONT_SANS)
        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
        .text_color(text)
        .child(label.into())
}

fn render_canvas(
    session: &DesktopSession,
    layout: &LayoutRects,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let nodes = ordered_plan_nodes(session);
    let canvas_w = layout.panel_body.w.max(820.0);
    let canvas_h = (layout.panel_body.h - 44.0).max(460.0);
    let card_w = ((canvas_w - 2.0 * CANVAS_PAD_X - 3.0 * CANVAS_COL_GAP) / 4.0)
        .floor()
        .clamp(184.0, 232.0);
    let positions = dag_positions(&nodes, canvas_w, canvas_h, card_w);

    type EdgeCurve = ([(f32, f32); 4], Token);
    let mut edge_curves: Vec<EdgeCurve> = Vec::new();
    for (from_id, to_id, status) in DAG_EDGES {
        if let Some(curve) = dag_edge_curve(from_id, to_id, &positions, card_w) {
            edge_curves.push((curve, status.color()));
        }
    }

    let edge_layer = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            for ([p0, p1, p2, p3], color) in &edge_curves {
                let mut builder = PathBuilder::stroke(px(1.5));
                builder.move_to(point(px(ox + p0.0), px(oy + p0.1)));
                builder.cubic_bezier_to(
                    point(px(ox + p3.0), px(oy + p3.1)),
                    point(px(ox + p1.0), px(oy + p1.1)),
                    point(px(ox + p2.0), px(oy + p2.1)),
                );
                if let Ok(path) = builder.build() {
                    window.paint_path(path, *color);
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    let mut graph_layer = div()
        .relative()
        .flex_1()
        .w_full()
        .bg(theme::BG)
        .overflow_hidden()
        .child(edge_layer);

    for node in &nodes {
        if let Some(&(x, y)) = positions.get(node.id.as_str()) {
            graph_layer = graph_layer.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .child(render_dag_card(session, node, card_w, bump, cx)),
            );
        }
    }

    let legend = div()
        .absolute()
        .left(px(16.0))
        .bottom(px(14.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(10.0))
        .h(px(26.0))
        .rounded(px(6.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .children(
            [EdgeStatus::Satisfied, EdgeStatus::Live, EdgeStatus::Waiting]
                .into_iter()
                .map(|status| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(div().w(px(12.0)).h(px(2.0)).bg(status.color()))
                        .child(components::text(
                            theme::size::TRAY_LABEL + bump,
                            theme::MUTED,
                            status.label(),
                        ))
                }),
        );

    graph_layer = graph_layer.child(legend);

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(44.0))
        .px(px(14.0))
        .bg(theme::NAV)
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(theme::STATUS_RED)
                        .font_family(theme::FONT_MONO)
                        .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                        .text_color(AgentState::Failed.color())
                        .child("Conflict"),
                )
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::BODY,
                    "stream.rs is also owned by Fallback marker.",
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    components::secondary_button("plan-resolve-conflict", "Resolve conflict")
                        .on_click(cx.listener(|session, _, _, cx| {
                            session.plan_sub_view = PlanSubView::Ownership;
                            cx.notify();
                        })),
                )
                .child(
                    components::primary_button("plan-run-ready", "Run ready").on_click(
                        cx.listener(|session, _, _, cx| {
                            let rpc =
                                session.store.submit(Command::RunReady(v1::RunReadyRequest {
                                    meta: Some(v1::CommandMeta::default()),
                                    selection_ref: None,
                                }));
                            session.rt.spawn(rpc);
                            cx.notify();
                        }),
                    ),
                ),
        );

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(graph_layer)
        .child(footer)
        .into_any_element()
}

fn render_dag_card(
    session: &DesktopSession,
    node: &v1::PlanNode,
    card_w: f32,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let kind_label = plan_kind_label(node.kind);
    let title = node_title(&node.id);
    let meta = dag_card_meta(session, node);
    let is_conflict = node.id == NODE_LOCATION_STREAM;
    let owner_id = node.owner.clone();

    div()
        .id(SharedString::from(format!("plan-node-card-{}", node.id)))
        .flex()
        .flex_col()
        .w(px(card_w))
        .h(px(CARD_H))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(if is_conflict {
            AgentState::Failed.color()
        } else {
            theme::CARD_EDGE
        })
        .overflow_hidden()
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .cursor_pointer()
        .on_click(cx.listener(move |session, _, _, cx| {
            session.open_agent_inline_by_id(&owner_id, cx);
        }))
        .child(div().w_full().h(px(2.0)).flex_none().bg(meta.state.color()))
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .justify_between()
                .px(px(10.0))
                .py(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(theme::RAISED)
                                .font_family(theme::FONT_SANS)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::MUTED)
                                .child(kind_label),
                        )
                        .child(
                            components::mono(
                                theme::size::MONO_COUNTER + bump,
                                theme::TERTIARY,
                                meta.progress_label,
                            )
                            .truncate(),
                        ),
                )
                .child(
                    div()
                        .font_family(theme::FONT_SANS)
                        .text_size(theme::type_px(theme::size::NODE_TITLE, bump))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::INK)
                        .truncate()
                        .child(title),
                )
                .child(
                    div().flex().flex_row().items_center().gap(px(4.0)).child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(meta.badge_bg)
                            .font_family(theme::FONT_MONO)
                            .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                            .text_color(meta.badge_fg)
                            .child(components::icon(
                                meta.state.icon_name(),
                                12.0,
                                meta.badge_fg,
                            ))
                            .child(meta.badge_text),
                    ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(theme::TRACK)
                        .child(
                            div()
                                .h_full()
                                .w(relative(meta.progress.clamp(0.0, 1.0)))
                                .rounded(px(2.0))
                                .bg(meta.state.color()),
                        ),
                ),
        )
        .into_any_element()
}

fn render_list(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let nodes = ordered_plan_nodes(session);
    let mut rows = div().flex().flex_col().gap(px(6.0));
    for node in &nodes {
        let (badge_text, badge_bg, badge_fg) = node_status_badge(session, node);
        let owner_id = node.owner.clone();
        let owner_name = session
            .agent(&node.owner)
            .map_or(node.owner.as_str(), |a| a.title.as_str())
            .to_owned();
        rows = rows.child(
            div()
                .id(SharedString::from(format!("plan-list-row-{}", node.id)))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .cursor_pointer()
                .on_click(cx.listener(move |session, _, _, cx| {
                    session.open_agent_inline_by_id(&owner_id, cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(64.0))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(theme::RAISED)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .text_color(theme::MUTED)
                                .child(plan_kind_label(node.kind)),
                        )
                        .child(
                            components::text(
                                theme::size::NODE_TITLE + bump,
                                theme::INK,
                                node_title(&node.id),
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::TERTIARY,
                            format!("rev {}", node.revision),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::MUTED,
                            owner_name,
                        ))
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(badge_bg)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .text_color(badge_fg)
                                .child(badge_text),
                        ),
                ),
        );
    }

    let compaction_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    components::text(
                        theme::size::CHROME + bump,
                        theme::INK,
                        "Milestone 01 · 18 verified",
                    )
                    .font_weight(FontWeight::MEDIUM),
                )
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::TERTIARY,
                    "Folded verified interior anchored at Position event (0 live blockers).",
                )),
        )
        .child(
            components::secondary_button("plan-compact-interior", "Compact verified interior")
                .on_click(cx.listener(|session, _, _, cx| {
                    let selection = session
                        .snapshot
                        .plan_nodes
                        .values()
                        .filter(|n| n.verdict == Some(v1::Verdict::Approve as i32))
                        .map(|n| v1::NodeRevisionPrecondition {
                            node_id: n.id.clone(),
                            expected_revision: n.revision,
                        })
                        .collect();
                    let rpc = session.store.compact_plan(MILESTONE_01, selection);
                    session.rt.spawn(rpc);
                    cx.notify();
                })),
        );

    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(12.0))
        .child(compaction_bar)
        .child(components::section_label("PLAN NODES"))
        .child(rows)
        .into_any_element()
}

fn render_findings_view(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .p(px(16.0))
                .gap(px(14.0))
                .overflow_hidden()
                .child(render_follow_ups_section(session, bump, cx))
                .child(render_plan_findings_section(session, bump)),
        )
        .child(render_land_lane_bar(session, bump, cx))
        .into_any_element()
}

fn render_land_lane_view(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let untriaged = lane_untriaged_count(session, NODE_MAP_VIEW);
    let checks_failing = pr_checks_failing(session, NODE_MAP_VIEW);
    let head_sha = lane_head_sha(session, NODE_MAP_VIEW);

    let stages = [
        (
            "Verify",
            if checks_failing { "7/8 passed" } else { "Pass" },
            !checks_failing,
        ),
        (
            "Triage",
            if untriaged > 0 { "Blocked" } else { "Cleared" },
            untriaged == 0,
        ),
        ("Merge", "Pending", false),
        ("Queue", "Pending", false),
        ("Cleanup", "Pending", false),
    ];

    let header = div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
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
                .child(
                    components::text(
                        theme::size::HEADING + bump,
                        theme::INK,
                        "Land Lane · Map view",
                    )
                    .font_weight(FontWeight::SEMIBOLD),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    format!("PR #248 · head {head_sha}"),
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .children(stages.into_iter().map(|(name, status, ok)| {
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(theme::RAISED)
                        .border_1()
                        .border_color(if ok {
                            AgentState::Running.color()
                        } else {
                            theme::LINE
                        })
                        .child(components::text(
                            theme::size::TRAY_LABEL + bump,
                            theme::INK,
                            name,
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            if ok {
                                AgentState::Running.color()
                            } else {
                                theme::TERTIARY
                            },
                            status,
                        ))
                })),
        );

    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            div()
                .id("plan-land-lane-scroll")
                .flex_1()
                .flex()
                .flex_col()
                .p(px(16.0))
                .gap(px(14.0))
                .overflow_y_scroll()
                .child(header)
                .child(render_verification_failure_card(session, bump, cx))
                .child(render_follow_ups_section(session, bump, cx)),
        )
        .child(render_land_lane_bar(session, bump, cx))
        .into_any_element()
}

fn render_verification_failure_card(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let land_eligible = lane_untriaged_count(session, NODE_MAP_VIEW) == 0
        && !pr_checks_failing(session, NODE_MAP_VIEW);
    let assigned = MAP_VIEW_ASSIGNED.load(Ordering::Relaxed);

    let assign_button = if land_eligible {
        components::secondary_button("land-assign-map-view", "Assign to Map view")
    } else {
        components::primary_button("land-assign-map-view", "Assign to Map view")
    }
    .on_click(cx.listener(|session, _, _, cx| {
        let thread_id = session
            .agent(AGENT_MAP_VIEW)
            .map(|a| a.thread_id.clone())
            .unwrap_or_else(|| THREAD_MAP_VIEW.to_owned());
        let message = format!(
            "Fix failing check {CHECK_REPLAY_KEEPS_MARKER} at tests/replay.rs:184: Expected Some(Marker {{ lat: 37.7749, lng: -122.4194, fallback: true }}), received None when out-of-order seq 41 < last_seq 42."
        );
        let rpc = session.store.enter_message(&thread_id, &message);
        let handle = session.rt.spawn(rpc);
        cx.spawn(async move |this, cx| {
            let outcome = handle.await;
            this.update(cx, |session, cx| {
                match outcome {
                    Ok(Ok(receipt)) if receipt.issue.is_none() => {
                        MAP_VIEW_ASSIGNED.store(true, Ordering::Relaxed);
                        session.last_error = None;
                    }
                    Ok(Ok(receipt)) => {
                        let code = receipt
                            .issue
                            .and_then(|i| i.code)
                            .and_then(|c| v1::IssueCode::try_from(c).ok());
                        session.last_error = Some(format!("assign to Map view: rejected ({code:?})"));
                    }
                    Ok(Err(error)) => {
                        session.last_error = Some(format!("assign to Map view: {error}"));
                    }
                    Err(join) => {
                        session.last_error = Some(format!("assign to Map view: {join}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }));

    let mut right_actions = div().flex().flex_row().items_center().gap(px(6.0));
    if assigned {
        right_actions = right_actions.child(
            div()
                .id("land-assigned-badge")
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(5.0))
                .bg(theme::STATUS_POSITIVE)
                .border_1()
                .border_color(AgentState::Running.color())
                .font_family(theme::FONT_MONO)
                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(AgentState::Running.color())
                .child("Assigned to Map view"),
        );
    }
    right_actions = right_actions.child(assign_button).child(
        components::secondary_button("land-retry-verification", "Retry verification").on_click(
            cx.listener(|session, _, _, cx| {
                let rpc = session.store.submit(Command::RunReady(v1::RunReadyRequest {
                    meta: Some(v1::CommandMeta::default()),
                    selection_ref: None,
                }));
                session.rt.spawn(rpc);
                cx.notify();
            }),
        ),
    );
    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(theme::STATUS_RED)
        .border_1()
        .border_color(AgentState::Failed.color())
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
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(theme::BG)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(AgentState::Failed.color())
                                .child(components::icon(
                                    AgentState::Failed.icon_name(),
                                    12.0,
                                    AgentState::Failed.color(),
                                ))
                                .child("Verification failure"),
                        )
                        .child(
                            components::mono(
                                theme::size::MONO_LOG + bump,
                                theme::INK,
                                CHECK_REPLAY_KEEPS_MARKER,
                            )
                            .font_weight(FontWeight::SEMIBOLD),
                        ),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    AgentState::Failed.color(),
                    "tests/replay.rs:184",
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(theme::BG)
                .border_1()
                .border_color(theme::LINE)
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    AgentState::Running.color(),
                    "Expected: Some(Marker { lat: 37.7749, lng: -122.4194, fallback: true })",
                ))
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    AgentState::Failed.color(),
                    "Received: None (marker cleared when out-of-order seq 41 < last_seq 42)",
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    components::secondary_button("land-open-report", "Open report").on_click(
                        cx.listener(|session, _, _, cx| {
                            session.pr_sub_tab = PrSubTab::Checks;
                            session.set_tab(PanelTab::Prs, cx);
                        }),
                    ),
                )
                .child(right_actions),
        )
        .into_any_element()
}

fn render_follow_ups_section(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let follow_ups = follow_up_findings(session);
    let untriaged = follow_ups
        .iter()
        .filter(|f| f.disposition.is_none() && f.state != Some(v1::FindingState::Resolved as i32))
        .count();

    let mut list = div().flex().flex_col().gap(px(8.0));
    for finding in follow_ups {
        let id = finding
            .r#ref
            .as_ref()
            .map(|r| r.id.clone())
            .unwrap_or_default();
        let kind_text = follow_up_kind_label(finding.kind);
        let confirmed_disp = finding
            .disposition
            .and_then(|d| v1::TriageDisposition::try_from(d).ok());
        let pending_disp = session.snapshot.pending_triage(&id);
        let status_pill = match (confirmed_disp, pending_disp) {
            (Some(disp), _) => div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(theme::STATUS_POSITIVE)
                .font_family(theme::FONT_MONO)
                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                .text_color(AgentState::Running.color())
                .child(disposition_label(disp)),
            (None, Some(disp)) => div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(theme::STATUS_BLUE)
                .font_family(theme::FONT_MONO)
                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                .text_color(AgentState::Waiting.color())
                .child(format!("{}…", disposition_label(disp))),
            (None, None) => div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(theme::STATUS_WARN)
                .font_family(theme::FONT_MONO)
                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                .text_color(AgentState::NeedsYou.color())
                .child("untriaged"),
        };

        let actions = [
            ("Fix now", v1::TriageDisposition::FixNow, None),
            ("Bind lane", v1::TriageDisposition::BoundLane, None),
            (
                "Defer",
                v1::TriageDisposition::Deferred,
                Some("deferred in review"),
            ),
            ("Spawn hotfix", v1::TriageDisposition::HotfixSpawned, None),
        ];

        let mut btn_row = div().flex().flex_row().items_center().gap(px(6.0));
        for (idx, (label, disp, reason)) in actions.into_iter().enumerate() {
            let finding_id = id.clone();
            let reason_owned = reason.map(str::to_owned);
            let selected = confirmed_disp == Some(disp);
            let btn_id = SharedString::from(format!("triage-btn-{id}-{idx}"));
            let btn = if selected {
                components::secondary_button(btn_id, label)
                    .bg(theme::TINT)
                    .border_color(theme::PRIMARY)
                    .text_color(theme::INK)
            } else {
                components::secondary_button(btn_id, label)
            };
            btn_row = btn_row.child(btn.on_click(cx.listener(move |session, _, _, cx| {
                session.triage_follow_up(&finding_id, disp, reason_owned.clone(), cx);
            })));
        }

        list = list.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(if confirmed_disp.is_none() {
                    AgentState::NeedsYou.color()
                } else {
                    theme::CARD_EDGE
                })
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
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(theme::RAISED)
                                        .font_family(theme::FONT_MONO)
                                        .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::ACCENT)
                                        .child(kind_text),
                                )
                                .child(status_pill)
                                .child(components::mono(
                                    theme::size::MONO_COUNTER + bump,
                                    theme::TERTIARY,
                                    format!(
                                        "{} · {}",
                                        node_title(&finding.lane_id),
                                        finding.reviewed_sha
                                    ),
                                )),
                        ),
                )
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::INK,
                    finding.summary.clone(),
                ))
                .child(btn_row),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label(format!(
                    "Follow-ups to triage ({untriaged})"
                )))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "review_submit(follow_ups[])",
                )),
        )
        .child(list)
        .into_any_element()
}

fn render_plan_findings_section(session: &DesktopSession, bump: f32) -> AnyElement {
    let findings = plan_findings_list(session);
    let mut rows = div().flex().flex_col().gap(px(6.0));
    for finding in findings {
        let (sev_label, sev_bg, sev_fg) = match finding
            .severity
            .and_then(|s| v1::Severity::try_from(s).ok())
        {
            Some(v1::Severity::P0) => ("P0", theme::STATUS_RED, AgentState::Failed.color()),
            Some(v1::Severity::P1) => ("P1", theme::STATUS_WARN, AgentState::NeedsYou.color()),
            _ => ("P2", theme::RAISED, theme::MUTED),
        };
        let disp_text = finding
            .disposition
            .and_then(|d| v1::TriageDisposition::try_from(d).ok())
            .map(disposition_label)
            .unwrap_or("untriaged");

        rows = rows.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(sev_bg)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(sev_fg)
                                .child(sev_label),
                        )
                        .child(components::text(
                            theme::size::CHROME + bump,
                            theme::BODY,
                            finding.summary.clone(),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::TERTIARY,
                            node_title(&finding.lane_id),
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::MUTED,
                            disp_text,
                        )),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(components::section_label("PLAN FINDINGS"))
        .child(rows)
        .into_any_element()
}

fn render_land_lane_bar(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let untriaged = lane_untriaged_count(session, NODE_MAP_VIEW);
    let checks_failing = pr_checks_failing(session, NODE_MAP_VIEW);
    let eligible = untriaged == 0 && !checks_failing;
    let head_sha = lane_head_sha(session, NODE_MAP_VIEW);

    let blocker_copy = if untriaged > 0 {
        format!("Blocked: triage {untriaged} review follow-ups before landing")
    } else if checks_failing {
        "Blocked: 1 check failing (replay_keeps_marker) before landing".to_owned()
    } else {
        format!("Ready to land Map view at {head_sha}.")
    };

    let land_button = if eligible {
        components::primary_button("plan-land-lane-cta", "Land Lane")
            .on_click(cx.listener(move |session, _, _, cx| {
                session.land_lane(NODE_MAP_VIEW, &head_sha, cx);
            }))
            .into_any_element()
    } else {
        div()
            .id("plan-land-lane-disabled")
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .h(px(28.0))
            .px(px(12.0))
            .rounded(px(7.0))
            .bg(theme::NAV)
            .border_1()
            .border_color(theme::HAIRLINE)
            .font_family(theme::FONT_SANS)
            .text_size(theme::type_px(theme::size::CHROME, bump))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::TERTIARY)
            .child("Land Lane")
            .into_any_element()
    };

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(48.0))
        .px(px(14.0))
        .bg(theme::NAV)
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(components::text(
            theme::size::CHROME + bump,
            if eligible {
                AgentState::Running.color()
            } else {
                theme::BODY
            },
            blocker_copy,
        ))
        .child(land_button)
        .into_any_element()
}

fn render_ownership_view(
    _session: &DesktopSession,
    bump: f32,
    _cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let locks = [
        (
            STREAM_RS,
            "Location stream / Fallback marker",
            "atlas-app",
            "Exclusive · v3 · Conflict",
            true,
        ),
        (
            "src/delivery/map.rs",
            "Map view",
            "atlas-app",
            "Exclusive · v3",
            false,
        ),
        (
            "tests/replay.rs",
            "Route replay",
            "atlas-app",
            "Shared read · v2",
            false,
        ),
        (
            "ios/CourierMap.swift",
            "Mobile bundle",
            "atlas-app",
            "Mutex · ios-01",
            false,
        ),
    ];

    let worktrees = [
        ("atlas-app", "feat/live-map", "Map view", "Clean · b21a4dc"),
        (
            "atlas-app",
            "feat/location-stream",
            "Location stream",
            "Conflict on stream.rs",
        ),
        ("atlas-api", "main", "Position event", "Verified · 9f1c2e0"),
        (
            "beacon",
            "fix/export-day",
            "Usage export",
            "Running checks · 7d3e5a2",
        ),
    ];

    let header_row = div()
        .flex()
        .flex_row()
        .items_center()
        .px(px(12.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(div().w(px(220.0)).child(components::section_label("FILE")))
        .child(div().flex_1().child(components::section_label("OWNER")))
        .child(
            div()
                .w(px(110.0))
                .child(components::section_label("REPOSITORY")),
        )
        .child(div().w(px(170.0)).child(components::section_label("LOCK")));

    let mut table = div()
        .flex()
        .flex_col()
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(header_row);

    for (file, owner, repo, lock, conflict) in locks {
        table = table.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .px(px(12.0))
                .py(px(9.0))
                .border_b_1()
                .border_color(theme::HAIRLINE)
                .child(div().w(px(220.0)).child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::INK,
                    file,
                )))
                .child(div().flex_1().child(components::text(
                    theme::size::CHROME + bump,
                    theme::BODY,
                    owner,
                )))
                .child(div().w(px(110.0)).child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    repo,
                )))
                .child(div().w(px(170.0)).child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    if conflict {
                        AgentState::Failed.color()
                    } else {
                        theme::TERTIARY
                    },
                    lock,
                ))),
        );
    }

    let mut wt_list = div().flex().flex_col().gap(px(6.0));
    for (repo, branch, owner, status) in worktrees {
        wt_list = wt_list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::INK,
                            repo,
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::ACCENT,
                            branch,
                        ))
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::MUTED,
                            owner,
                        )),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    status,
                )),
        );
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(14.0))
        .child(components::section_label("FILE OWNERSHIP LOCKS"))
        .child(table)
        .child(components::section_label("UMBRELLA WORKTREES"))
        .child(wt_list)
        .into_any_element()
}

fn ordered_plan_nodes(session: &DesktopSession) -> Vec<&v1::PlanNode> {
    let preferred = [
        NODE_POSITION_EVENT,
        NODE_REFRESH_INTERVAL,
        NODE_MAP_VIEW,
        NODE_LOCATION_STREAM,
        NODE_ROUTE_REPLAY,
        NODE_MOBILE_BUNDLE,
        NODE_FALLBACK_MARKER,
    ];
    let mut out: Vec<&v1::PlanNode> = Vec::with_capacity(session.snapshot.plan_nodes.len());
    for id in preferred {
        if let Some(node) = session.snapshot.plan_nodes.get(id) {
            out.push(node);
        }
    }
    for node in session.snapshot.plan_nodes.values() {
        if !preferred.contains(&node.id.as_str()) {
            out.push(node);
        }
    }
    out
}

fn dag_positions<'a>(
    nodes: &[&'a v1::PlanNode],
    canvas_w: f32,
    canvas_h: f32,
    card_w: f32,
) -> HashMap<&'a str, (f32, f32)> {
    let col_pitch = ((canvas_w - 2.0 * CANVAS_PAD_X - card_w) / 3.0)
        .floor()
        .max(card_w + 16.0);
    let usable_h = (canvas_h - 32.0).max(3.0 * CARD_H + 56.0);
    let row_gap = ((usable_h - 3.0 * CARD_H) / 2.0).clamp(28.0, 56.0);
    let total_h = 3.0 * CARD_H + 2.0 * row_gap;
    let top_y = ((canvas_h - total_h) * 0.44).max(16.0).round();
    let row_y = |row: usize| (top_y + row as f32 * (CARD_H + row_gap)).round();

    let mut map = HashMap::new();
    let mut extra_row = 1usize;
    for node in nodes {
        let (col, row) = match node.id.as_str() {
            NODE_POSITION_EVENT => (0, 0),
            NODE_REFRESH_INTERVAL => (0, 1),
            NODE_MAP_VIEW => (1, 0),
            NODE_LOCATION_STREAM => (1, 1),
            NODE_FALLBACK_MARKER => (2, 1),
            NODE_MOBILE_BUNDLE => (2, 2),
            NODE_ROUTE_REPLAY => (3, 0),
            _ => {
                let r = extra_row;
                extra_row += 1;
                (3, r)
            }
        };
        let x = CANVAS_PAD_X + col as f32 * col_pitch;
        map.insert(node.id.as_str(), (x, row_y(row)));
    }
    map
}

fn dag_edge_curve(
    from_id: &str,
    to_id: &str,
    positions: &HashMap<&str, (f32, f32)>,
    card_w: f32,
) -> Option<[(f32, f32); 4]> {
    let &(fx, fy) = positions.get(from_id)?;
    let &(tx, ty) = positions.get(to_id)?;
    let x0 = fx + card_w;
    let x3 = tx;

    if from_id == NODE_REFRESH_INTERVAL && to_id == NODE_FALLBACK_MARKER {
        let y_end = fy + CARD_H * 0.78;
        let blocker_bottom = positions
            .iter()
            .filter(|&(&id, &(bx, _))| id != from_id && id != to_id && bx + card_w > x0 && bx < x3)
            .map(|(_, &(_, by))| by + CARD_H)
            .fold(fy + CARD_H, f32::max);
        let y_ctrl = y_end + ((blocker_bottom + 18.0 - y_end) / 0.42).max(76.0);
        return Some([(x0, y_end), (x0, y_ctrl), (x3, y_ctrl), (x3, y_end)]);
    }

    Some(edge_curve((x0, fy + CARD_H / 2.0), (x3, ty + CARD_H / 2.0)))
}

struct DagCardMeta {
    state: AgentState,
    badge_text: String,
    badge_bg: Token,
    badge_fg: Token,
    progress_label: String,
    progress: f32,
}

fn dag_card_meta(session: &DesktopSession, node: &v1::PlanNode) -> DagCardMeta {
    match node.id.as_str() {
        NODE_POSITION_EVENT => DagCardMeta {
            state: AgentState::Done,
            badge_text: "Verified".to_owned(),
            badge_bg: theme::STATUS_POSITIVE,
            badge_fg: AgentState::Running.color(),
            progress_label: "Spec 3/3".to_owned(),
            progress: 1.0,
        },
        NODE_MAP_VIEW => DagCardMeta {
            state: AgentState::Running,
            badge_text: "Approved".to_owned(),
            badge_bg: theme::STATUS_POSITIVE,
            badge_fg: AgentState::Running.color(),
            progress_label: "Build 3/4".to_owned(),
            progress: 0.75,
        },
        NODE_LOCATION_STREAM => DagCardMeta {
            state: AgentState::Failed,
            badge_text: "File conflict".to_owned(),
            badge_bg: theme::STATUS_RED,
            badge_fg: AgentState::Failed.color(),
            progress_label: "Spec 2/3".to_owned(),
            progress: 0.67,
        },
        NODE_FALLBACK_MARKER => DagCardMeta {
            state: AgentState::Waiting,
            badge_text: "In review".to_owned(),
            badge_bg: theme::STATUS_BLUE,
            badge_fg: AgentState::Waiting.color(),
            progress_label: "Review 1/3".to_owned(),
            progress: 0.33,
        },
        NODE_MOBILE_BUNDLE => {
            let res = node.exclusive_resource.as_deref().unwrap_or("ios-01");
            DagCardMeta {
                state: AgentState::Queued,
                badge_text: format!("Mutex · {res}"),
                badge_bg: theme::STATUS_PURPLE,
                badge_fg: AgentState::Queued.color(),
                progress_label: "0/4".to_owned(),
                progress: 0.08,
            }
        }
        NODE_ROUTE_REPLAY => {
            let sha = node.reviewed_sha.as_deref().unwrap_or(HEAD_248);
            let count = node.review_count.max(2);
            DagCardMeta {
                state: AgentState::Running,
                badge_text: format!("Pass · {count}/3 · {sha}"),
                badge_bg: theme::STATUS_POSITIVE,
                badge_fg: AgentState::Running.color(),
                progress_label: format!("{count}/3"),
                progress: (count as f32 / 3.0).clamp(0.0, 1.0),
            }
        }
        NODE_REFRESH_INTERVAL => DagCardMeta {
            state: AgentState::NeedsYou,
            badge_text: "Needs you".to_owned(),
            badge_bg: theme::STATUS_WARN,
            badge_fg: AgentState::NeedsYou.color(),
            progress_label: "Blocking".to_owned(),
            progress: 0.5,
        },
        _ => {
            let (badge_text, badge_bg, badge_fg) = node_status_badge(session, node);
            DagCardMeta {
                state: AgentState::Waiting,
                badge_text,
                badge_bg,
                badge_fg,
                progress_label: format!("rev {}", node.revision),
                progress: 0.5,
            }
        }
    }
}

fn node_title(id: &str) -> String {
    match id {
        NODE_POSITION_EVENT => "Position event".to_owned(),
        NODE_MAP_VIEW => "Map view".to_owned(),
        NODE_LOCATION_STREAM => "Location stream".to_owned(),
        NODE_FALLBACK_MARKER => "Fallback marker".to_owned(),
        NODE_MOBILE_BUNDLE => "Mobile bundle".to_owned(),
        NODE_ROUTE_REPLAY => "Route replay".to_owned(),
        NODE_REFRESH_INTERVAL => "Refresh interval".to_owned(),
        other => {
            let trimmed = other.strip_prefix("node-").unwrap_or(other);
            let mut chars = trimmed.chars();
            match chars.next() {
                Some(first) => {
                    format!(
                        "{}{}",
                        first.to_uppercase(),
                        chars.as_str().replace('-', " ")
                    )
                }
                None => other.to_owned(),
            }
        }
    }
}

fn plan_kind_label(kind: Option<i32>) -> &'static str {
    match kind.and_then(|k| v1::PlanNodeKind::try_from(k).ok()) {
        Some(v1::PlanNodeKind::Seam) => "Seam",
        Some(v1::PlanNodeKind::Lane) => "Lane",
        Some(v1::PlanNodeKind::Build) => "Build",
        Some(v1::PlanNodeKind::Review) => "Review",
        Some(v1::PlanNodeKind::Decision) => "Decision",
        Some(v1::PlanNodeKind::Hotfix) => "Hotfix",
        None => "Node",
    }
}

fn node_status_badge(session: &DesktopSession, node: &v1::PlanNode) -> (String, Token, Token) {
    if node.id == NODE_LOCATION_STREAM {
        return (
            "File conflict".to_owned(),
            theme::STATUS_RED,
            AgentState::Failed.color(),
        );
    }
    if let Some(res) = &node.exclusive_resource {
        return (
            format!("Mutex · {res}"),
            theme::STATUS_PURPLE,
            AgentState::Queued.color(),
        );
    }
    if node.id == NODE_ROUTE_REPLAY {
        let sha = node.reviewed_sha.as_deref().unwrap_or(HEAD_248);
        return (
            format!("Pass · {}/3 · {sha}", node.review_count.max(2)),
            theme::STATUS_POSITIVE,
            AgentState::Running.color(),
        );
    }
    if node.id == NODE_REFRESH_INTERVAL {
        return (
            "Needs you".to_owned(),
            theme::STATUS_WARN,
            AgentState::NeedsYou.color(),
        );
    }
    if node.id == NODE_MAP_VIEW {
        let untriaged = session.snapshot.untriaged(NODE_MAP_VIEW).len();
        if untriaged > 0 {
            return (
                format!("{untriaged} follow-ups"),
                theme::STATUS_WARN,
                AgentState::NeedsYou.color(),
            );
        }
    }
    if node.verdict == Some(v1::Verdict::Approve as i32) {
        let sha = node.reviewed_sha.as_deref().unwrap_or("ok");
        return (
            format!("Pass · {sha}"),
            theme::STATUS_POSITIVE,
            AgentState::Running.color(),
        );
    }
    (
        "Waiting".to_owned(),
        theme::STATUS_BLUE,
        AgentState::Waiting.color(),
    )
}

fn plan_findings_list(session: &DesktopSession) -> Vec<&v1::Finding> {
    let mut out: Vec<&v1::Finding> = session
        .snapshot
        .findings
        .values()
        .filter(|f| f.severity.is_some())
        .collect();
    out.sort_by_key(|f| f.severity.unwrap_or(99));
    out
}

fn follow_up_findings(session: &DesktopSession) -> Vec<&v1::Finding> {
    session
        .snapshot
        .findings
        .values()
        .filter(|f| f.kind.is_some())
        .collect()
}

fn total_untriaged(session: &DesktopSession) -> usize {
    session
        .snapshot
        .findings
        .values()
        .filter(|f| f.disposition.is_none() && f.state != Some(v1::FindingState::Resolved as i32))
        .count()
}

fn lane_untriaged_count(session: &DesktopSession, lane_id: &str) -> usize {
    session.snapshot.untriaged(lane_id).len()
}

fn pr_checks_failing(session: &DesktopSession, lane_id: &str) -> bool {
    if let Some(gate) = session.snapshot.lane_gates.get(lane_id) {
        return !gate.eligible && lane_untriaged_count(session, lane_id) == 0;
    }
    session.snapshot.prs.contains_key(PR_248) && lane_id == NODE_MAP_VIEW
}

fn lane_head_sha(session: &DesktopSession, lane_id: &str) -> String {
    session
        .snapshot
        .prs
        .values()
        .find(|p| p.lane_id == lane_id)
        .map(|p| p.head_sha.clone())
        .unwrap_or_else(|| HEAD_248.to_owned())
}

fn follow_up_kind_label(kind: Option<i32>) -> &'static str {
    match kind.and_then(|k| v1::FollowUpKind::try_from(k).ok()) {
        Some(v1::FollowUpKind::CorrectnessEdge) => "correctness_edge",
        Some(v1::FollowUpKind::TestGap) => "test_gap",
        Some(v1::FollowUpKind::Invariant) => "invariant",
        Some(v1::FollowUpKind::Cleanup) => "cleanup",
        None => "follow_up",
    }
}

fn disposition_label(disposition: v1::TriageDisposition) -> &'static str {
    match disposition {
        v1::TriageDisposition::FixNow => "Fix now",
        v1::TriageDisposition::BoundLane => "Bound lane",
        v1::TriageDisposition::Deferred => "Deferred",
        v1::TriageDisposition::HotfixSpawned => "Hotfix spawned",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_cubic(curve: [(f32, f32); 4], t: f32) -> (f32, f32) {
        let u = 1.0 - t;
        let x = u * u * u * curve[0].0
            + 3.0 * u * u * t * curve[1].0
            + 3.0 * u * t * t * curve[2].0
            + t * t * t * curve[3].0;
        let y = u * u * u * curve[0].1
            + 3.0 * u * u * t * curve[1].1
            + 3.0 * u * t * t * curve[2].1
            + t * t * t * curve[3].1;
        (x, y)
    }

    #[test]
    fn dag_edges_never_pass_behind_intervening_cards() {
        let node_ids = [
            NODE_POSITION_EVENT,
            NODE_REFRESH_INTERVAL,
            NODE_MAP_VIEW,
            NODE_LOCATION_STREAM,
            NODE_FALLBACK_MARKER,
            NODE_MOBILE_BUNDLE,
            NODE_ROUTE_REPLAY,
        ];
        let owned: Vec<v1::PlanNode> = node_ids
            .iter()
            .map(|id| v1::PlanNode {
                id: (*id).to_owned(),
                ..Default::default()
            })
            .collect();
        let refs: Vec<&v1::PlanNode> = owned.iter().collect();

        for (canvas_w, canvas_h) in [(820.0, 460.0), (1120.0, 620.0), (1560.0, 820.0)] {
            let card_w = ((canvas_w - 2.0 * CANVAS_PAD_X - 3.0 * CANVAS_COL_GAP) / 4.0)
                .floor()
                .clamp(184.0, 232.0);
            let positions = dag_positions(&refs, canvas_w, canvas_h, card_w);

            for (from_id, to_id, _) in DAG_EDGES {
                let curve = dag_edge_curve(from_id, to_id, &positions, card_w)
                    .expect("edge curve should exist for every DAG edge");
                for step in 1..50 {
                    let t = step as f32 / 50.0;
                    let (px_x, px_y) = eval_cubic(curve, t);
                    for (&card_id, &(cx, cy)) in &positions {
                        if card_id == from_id || card_id == to_id {
                            continue;
                        }
                        let hits = px_x >= cx - 2.0
                            && px_x <= cx + card_w + 2.0
                            && px_y >= cy - 2.0
                            && px_y <= cy + CARD_H + 2.0;
                        assert!(
                            !hits,
                            "edge {from_id} -> {to_id} at t={t:.2} ({px_x:.1},{px_y:.1}) intersects {card_id} ({cx:.1}..{:.1}, {cy:.1}..{:.1}) on {canvas_w}x{canvas_h}",
                            cx + card_w,
                            cy + CARD_H
                        );
                    }
                }
            }
        }
    }
}
