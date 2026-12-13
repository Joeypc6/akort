//! PRs: linked pull requests, AI review guide, checks, follow-ups triage and Change Drawer.

use std::collections::BTreeSet;

use akort_client::Command;
use akort_client::shadow::atlas::{
    AGENT_MAP_VIEW, CHECK_REPLAY_KEEPS_MARKER, HEAD_248, NODE_MAP_VIEW, PR_193, PR_248, PR_251,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::components;
use crate::layout::{self, LayoutRects};
use crate::session::{DesktopSession, PopoutSurface, PrSubTab, WindowKey};
use crate::theme::{self, AgentState, Token};
use crate::v1;
use crate::views::popout::PopoutLocalState;

/// Window-local PR view state for detached PR pop-outs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrViewState {
    pub selected_pr_id: String,
    pub pr_sub_tab: PrSubTab,
    pub pr_diff_open: bool,
}

/// Which window's state PR handlers read and mutate; a pop-out never touches the main window's fields.
#[derive(Clone)]
pub enum PrInteractionTarget {
    MainWindow,
    Popout(Entity<PopoutLocalState>),
}

impl PrInteractionTarget {
    pub fn view(&self, session: &DesktopSession, cx: &App) -> PrViewState {
        match self {
            Self::MainWindow => PrViewState {
                selected_pr_id: session.selected_pr_id.clone(),
                pr_sub_tab: session.pr_sub_tab,
                pr_diff_open: session.pr_diff_open,
            },
            Self::Popout(local) => {
                let st = local.read(cx);
                PrViewState {
                    selected_pr_id: st.selected_pr_id.clone(),
                    pr_sub_tab: st.pr_sub_tab,
                    pr_diff_open: st.pr_diff_open,
                }
            }
        }
    }

    pub fn mission_id(&self, session: &DesktopSession, cx: &App) -> String {
        match self {
            Self::MainWindow => session.active_mission_id.clone(),
            Self::Popout(local) => local.read(cx).mission_id.clone(),
        }
    }

    pub fn update(
        &self,
        session: &mut DesktopSession,
        cx: &mut Context<DesktopSession>,
        mutate: impl FnOnce(&mut PrViewState),
    ) {
        match self {
            Self::MainWindow => {
                let mut view = PrViewState {
                    selected_pr_id: session.selected_pr_id.clone(),
                    pr_sub_tab: session.pr_sub_tab,
                    pr_diff_open: session.pr_diff_open,
                };
                mutate(&mut view);
                session.selected_pr_id = view.selected_pr_id;
                session.pr_sub_tab = view.pr_sub_tab;
                session.pr_diff_open = view.pr_diff_open;
                cx.notify();
            }
            Self::Popout(local) => {
                local.update(cx, |state, cx| {
                    let mut view = PrViewState {
                        selected_pr_id: state.selected_pr_id.clone(),
                        pr_sub_tab: state.pr_sub_tab,
                        pr_diff_open: state.pr_diff_open,
                    };
                    mutate(&mut view);
                    state.selected_pr_id = view.selected_pr_id;
                    state.pr_sub_tab = view.pr_sub_tab;
                    state.pr_diff_open = view.pr_diff_open;
                    cx.notify();
                });
            }
        }
    }
}

struct DiffLine {
    line_no: &'static str,
    prefix: &'static str,
    code: &'static str,
    selected: bool,
    kind: DiffKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffKind {
    Context,
    Added,
    Removed,
}

const MAP_DIFF_LINES: [DiffLine; 10] = [
    DiffLine {
        line_no: "84",
        prefix: " ",
        code: "impl CourierMap {",
        selected: false,
        kind: DiffKind::Context,
    },
    DiffLine {
        line_no: "85",
        prefix: " ",
        code: "    pub fn apply_batch(&mut self, batch: PositionBatch) {",
        selected: false,
        kind: DiffKind::Context,
    },
    DiffLine {
        line_no: "86",
        prefix: "-",
        code: "        self.marker = batch.latest().map(Marker::from);",
        selected: false,
        kind: DiffKind::Removed,
    },
    DiffLine {
        line_no: "87",
        prefix: "+",
        code: "        if let Some(pos) = batch.ordered_latest(self.last_seq) {",
        selected: true,
        kind: DiffKind::Added,
    },
    DiffLine {
        line_no: "88",
        prefix: "+",
        code: "            self.last_seq = pos.seq;",
        selected: true,
        kind: DiffKind::Added,
    },
    DiffLine {
        line_no: "89",
        prefix: "+",
        code: "            self.marker = Some(Marker::from(pos));",
        selected: true,
        kind: DiffKind::Added,
    },
    DiffLine {
        line_no: "90",
        prefix: "+",
        code: "        } else if self.marker.is_none() {",
        selected: false,
        kind: DiffKind::Added,
    },
    DiffLine {
        line_no: "91",
        prefix: "+",
        code: "            self.marker = self.fallback_marker.clone();",
        selected: false,
        kind: DiffKind::Added,
    },
    DiffLine {
        line_no: "92",
        prefix: "+",
        code: "        }",
        selected: false,
        kind: DiffKind::Added,
    },
    DiffLine {
        line_no: "93",
        prefix: " ",
        code: "    }",
        selected: false,
        kind: DiffKind::Context,
    },
];

/// Fills `layout.panel` (36px toolbar + PR header, sub-tab body, Change Drawer and action strip).
pub fn render_prs(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    render_prs_for_target(session, layout, &PrInteractionTarget::MainWindow, cx)
}

/// Renders PRs against `target` so a detached pop-out keeps its own PR selection and sub-tab state.
pub fn render_prs_for_target(
    session: &DesktopSession,
    layout: &LayoutRects,
    target: &PrInteractionTarget,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let view = target.view(session, cx);
    let selected = selected_pr(session, &view.selected_pr_id);
    let drawer_open = view.pr_diff_open || view.pr_sub_tab == PrSubTab::Changes;

    let body = match view.pr_sub_tab {
        PrSubTab::Overview => render_ai_review_guide(session, selected, target, bump, cx),
        PrSubTab::Checks => render_checks(session, selected, bump, cx),
        PrSubTab::Threads => render_threads(selected, bump),
        PrSubTab::Changes => render_changes_list(session, target, bump, cx),
        PrSubTab::Guide => render_pr_follow_ups(session, bump, cx),
    };

    let mut content = div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .child(render_pr_header(session, selected, &view, target, bump, cx))
        .child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(body));

    if drawer_open {
        content = content.child(render_change_drawer(session, selected, target, bump, cx));
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(render_toolbar(session, &view, target, bump, cx))
        .child(content)
        .child(render_action_strip(
            session,
            selected,
            &view.selected_pr_id,
            drawer_open,
            bump,
            cx,
        ))
        .into_any_element()
}

fn render_toolbar(
    session: &DesktopSession,
    view: &PrViewState,
    target: &PrInteractionTarget,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let linked_count = session
        .snapshot
        .prs
        .values()
        .filter(|pr| !pr.lane_id.is_empty())
        .count()
        .max(3);
    let repo_count = session
        .snapshot
        .prs
        .values()
        .map(|pr| pr.repo_id.as_str())
        .collect::<BTreeSet<_>>()
        .len()
        .max(2);

    let selector_items = [
        (PR_248, "atlas-app #248"),
        (PR_193, "#193 Map tiles"),
        (PR_251, "#251 Offline banner"),
    ];
    let mut selectors = div().flex().flex_row().items_center().gap(px(4.0));
    for (idx, (id, label)) in selector_items.into_iter().enumerate() {
        let active = view.selected_pr_id == id;
        let pr_id = id.to_owned();
        let select_target = target.clone();
        selectors = selectors.child(
            components::pill_chip(label, active)
                .id(("pr-selector", idx))
                .cursor_pointer()
                .on_click(cx.listener(move |session, _, _, cx| {
                    let next_id = pr_id.clone();
                    select_target.update(session, cx, |v| {
                        v.selected_pr_id = next_id;
                    });
                })),
        );
    }

    let watch_pr_id = view.selected_pr_id.clone();
    let watch_pill = div()
        .id("pr-watch-toggle")
        .flex()
        .items_center()
        .h(px(24.0))
        .px(px(9.0))
        .rounded_full()
        .bg(theme::STATUS_POSITIVE)
        .border_1()
        .border_color(AgentState::Running.color())
        .font_family(theme::FONT_SANS)
        .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
        .text_color(AgentState::Running.color())
        .cursor_pointer()
        .child("Watch PR · On")
        .on_click(cx.listener(move |session, _, _, cx| {
            let rpc = session.store.submit(Command::WatchPr(v1::WatchPrRequest {
                meta: Some(v1::CommandMeta {
                    target: Some(v1::Target {
                        entity_id: Some(watch_pr_id.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                enabled: true,
            }));
            session.rt.spawn(rpc);
            cx.notify();
        }));

    let popout_target = target.clone();
    let popout_btn = components::secondary_button("pr-popout", "Pop out")
        .h(px(24.0))
        .px(px(9.0))
        .on_click(cx.listener(move |session, _, window, cx| {
            let key = WindowKey {
                mission_id: popout_target.mission_id(session, cx),
                surface: PopoutSurface::Prs,
                target_id: popout_target.view(session, cx).selected_pr_id,
            };
            session.open_or_focus_popout(key, window, cx);
        }));

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(layout::PANEL_TOOLBAR_H))
        .px(px(12.0))
        .gap(px(8.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::INK,
                        format!("{linked_count} linked PRs / {repo_count} repositories"),
                    )
                    .font_weight(FontWeight::MEDIUM),
                )
                .child(selectors),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(watch_pill)
                .child(popout_btn),
        )
        .into_any_element()
}

fn render_pr_header(
    session: &DesktopSession,
    pr: Option<&v1::PullRequest>,
    view: &PrViewState,
    target: &PrInteractionTarget,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let pr_id = pr
        .and_then(|p| p.r#ref.as_ref())
        .map_or(view.selected_pr_id.as_str(), |r| r.id.as_str());
    let title = pr_title(pr_id, pr);
    let branch_line = pr.map_or_else(
        || "feat/live-map → main".to_owned(),
        |p| format!("{} → {}", p.branch, p.base),
    );
    let head_sha = pr.map_or(HEAD_248, |p| p.head_sha.as_str());
    let untriaged = pr_untriaged_count(session);

    let sub_tabs = [
        (PrSubTab::Overview, "AI review guide".to_owned()),
        (PrSubTab::Checks, "Checks 8".to_owned()),
        (PrSubTab::Threads, "Threads 2".to_owned()),
        (PrSubTab::Changes, "Changes 4".to_owned()),
        (PrSubTab::Guide, format!("Follow-ups {untriaged}")),
    ];

    let mut tab_row = div().flex().flex_row().items_center().gap(px(6.0));
    for (tab, label) in sub_tabs {
        let active = view.pr_sub_tab == tab;
        let tab_target = target.clone();
        tab_row = tab_row.child(
            components::pill_chip(label, active)
                .id(("pr-subtab", tab as usize))
                .cursor_pointer()
                .on_click(cx.listener(move |session, _, _, cx| {
                    tab_target.update(session, cx, |v| {
                        v.pr_sub_tab = tab;
                        v.pr_diff_open = tab == PrSubTab::Changes;
                    });
                })),
        );
    }

    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(10.0))
        .px(px(16.0))
        .py(px(12.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    components::text(theme::size::HEADING + bump, theme::INK, title)
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(theme::STATUS_POSITIVE)
                        .font_family(theme::FONT_MONO)
                        .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                        .text_color(AgentState::Running.color())
                        .child("Route replay · 2/3 · Pass"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::ACCENT,
                    branch_line,
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    format!("head {head_sha}"),
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "4 files · +84 −12",
                )),
        )
        .child(tab_row)
        .into_any_element()
}

fn render_ai_review_guide(
    session: &DesktopSession,
    pr: Option<&v1::PullRequest>,
    target: &PrInteractionTarget,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let head = pr.map_or(HEAD_248, |p| p.head_sha.as_str());
    let branch = pr.map_or("feat/live-map", |p| p.branch.as_str());
    let untriaged = pr_untriaged_count(session);

    let narrative_card = div()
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
                .child(components::section_label("AI REVIEW NARRATIVE"))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    format!("{branch} · head {head}"),
                )),
        )
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            "Guards out-of-order GPS batches with last_seq in CourierMap::apply_batch, preserves the fallback marker across reconnects, adds stream backoff in stream.rs, and wires PositionEvent into ios/CourierMap.swift with 8 route replay fixtures.",
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .pt(px(2.0))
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
                                .bg(theme::STATUS_WARN)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .text_color(AgentState::NeedsYou.color())
                                .child("Risk · Stream"),
                        )
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::BODY,
                            "src/location/stream.rs overlaps Fallback marker lock; confirm single reconnect timer on network flap.",
                        )),
                )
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
                                .bg(theme::RAISED)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .text_color(theme::ACCENT)
                                .child("Gate"),
                        )
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::MUTED,
                            format!(
                                "Route replay passed 2/3 reviews; {untriaged} review follow-ups require triage before landing."
                            ),
                        )),
                ),
        );

    let failed_ci_card = div()
        .flex()
        .flex_col()
        .gap(px(8.0))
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
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(theme::BG)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(AgentState::Failed.color())
                                .child("✕ Failed CI"),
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
                    "7/8 passed · tests/replay.rs:184",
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
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::BODY,
                    "Blocks Merge queue and Land Lane until replay_keeps_marker passes.",
                ))
                .child(
                    components::secondary_button("pr-overview-view-checks", "View checks (8)")
                        .h(px(24.0))
                        .px(px(8.0))
                        .on_click(cx.listener({
                            let checks_target = target.clone();
                            move |session, _, _, cx| {
                                checks_target.update(session, cx, |v| {
                                    v.pr_sub_tab = PrSubTab::Checks;
                                });
                            }
                        })),
                ),
        );

    let threads_preview = [
        (
            "src/delivery/map.rs:87-89",
            "Open · 2 comments",
            "Confirm ordered_latest preserves the previous marker when an older GPS batch arrives after reconnect.",
        ),
        (
            "tests/replay.rs:184",
            "Open · 1 comment",
            "replay_keeps_marker asserts non-empty marker after out-of-order replay batch.",
        ),
    ];

    let mut thread_cards = div().flex().flex_col().gap(px(6.0));
    for (idx, (loc, meta, summary)) in threads_preview.into_iter().enumerate() {
        thread_cards = thread_cards.child(
            div()
                .id(("pr-overview-thread", idx))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::CARD_EDGE)
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .cursor_pointer()
                .on_click(cx.listener({
                    let threads_target = target.clone();
                    move |session, _, _, cx| {
                        threads_target.update(session, cx, |v| {
                            v.pr_sub_tab = PrSubTab::Threads;
                        });
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(components::mono(
                            theme::size::MONO_LOG + bump,
                            theme::ACCENT,
                            loc,
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::TERTIARY,
                            meta,
                        )),
                )
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::BODY,
                    summary,
                )),
        );
    }

    div()
        .id("pr-overview-scroll")
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(12.0))
        .overflow_y_scroll()
        .child(narrative_card)
        .child(failed_ci_card)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(components::section_label("UNRESOLVED THREADS (2)"))
                .child(thread_cards),
        )
        .into_any_element()
}

fn render_checks(
    _session: &DesktopSession,
    _pr: Option<&v1::PullRequest>,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let checks = [
        ("build", true, "14s"),
        ("clippy", true, "19s"),
        ("fmt", true, "3s"),
        ("unit", true, "22s"),
        ("integration", true, "41s"),
        (CHECK_REPLAY_KEEPS_MARKER, false, "tests/replay.rs:184"),
        ("android", true, "1m 12s"),
        ("ios", true, "1m 28s"),
    ];

    let mut rows = div().flex().flex_col().gap(px(6.0));
    for (name, passed, detail) in checks {
        rows = rows.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(if passed {
                    theme::PANEL
                } else {
                    theme::STATUS_RED
                })
                .border_1()
                .border_color(if passed {
                    theme::CARD_EDGE
                } else {
                    AgentState::Failed.color()
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            if passed {
                                AgentState::Running.color()
                            } else {
                                AgentState::Failed.color()
                            },
                            if passed { "✓" } else { "✕" },
                        ))
                        .child(components::mono(
                            theme::size::MONO_LOG + bump,
                            theme::INK,
                            name,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            if passed {
                                theme::TERTIARY
                            } else {
                                AgentState::Failed.color()
                            },
                            detail,
                        ))
                        .when(!passed, |row| {
                            row.child(
                                components::secondary_button(
                                    "pr-check-send-map",
                                    "Send to Map view",
                                )
                                .h(px(24.0))
                                .px(px(8.0))
                                .on_click(cx.listener(
                                    |session, _, _, cx| {
                                        session.select_agent(Some(AGENT_MAP_VIEW.to_owned()), cx);
                                    },
                                )),
                            )
                        }),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("CHECKS · 7 of 8 passed"))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    AgentState::Failed.color(),
                    "1 failed · replay_keeps_marker",
                )),
        )
        .child(rows)
        .into_any_element()
}

fn render_threads(_pr: Option<&v1::PullRequest>, bump: f32) -> AnyElement {
    let threads = [
        (
            "src/delivery/map.rs:87-89",
            "Open · 2 comments",
            "Confirm ordered_latest preserves the previous marker when an older GPS batch arrives after reconnect.",
        ),
        (
            "tests/replay.rs:184",
            "Open · 1 comment",
            "replay_keeps_marker asserts non-empty marker after out-of-order replay batch.",
        ),
    ];

    let mut list = div().flex().flex_col().gap(px(8.0));
    for (loc, meta, summary) in threads {
        list = list.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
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
                        .child(components::mono(
                            theme::size::MONO_LOG + bump,
                            theme::ACCENT,
                            loc,
                        ))
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::TERTIARY,
                            meta,
                        )),
                )
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::BODY,
                    summary,
                )),
        );
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(10.0))
        .child(components::section_label("REVIEW THREADS (2)"))
        .child(list)
        .into_any_element()
}

fn render_changes_list(
    _session: &DesktopSession,
    target: &PrInteractionTarget,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let files = [
        ("src/delivery/map.rs", "+14 −3"),
        ("tests/replay.rs", "+41 −0"),
        ("src/location/stream.rs", "+21 −7"),
        ("ios/CourierMap.swift", "+8 −2"),
    ];

    let mut list = div().flex().flex_col().gap(px(6.0));
    for (idx, (path, stat)) in files.into_iter().enumerate() {
        list = list.child(
            div()
                .id(("pr-change-file", idx))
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
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .cursor_pointer()
                .on_click(cx.listener({
                    let diff_target = target.clone();
                    move |session, _, _, cx| {
                        diff_target.update(session, cx, |v| {
                            v.pr_diff_open = true;
                        });
                    }
                }))
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::INK,
                    path,
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    stat,
                )),
        );
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(10.0))
        .child(components::section_label("CHANGED FILES (4)"))
        .child(list)
        .into_any_element()
}

fn render_pr_follow_ups(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let follow_ups: Vec<&v1::Finding> = session
        .snapshot
        .findings
        .values()
        .filter(|f| f.kind.is_some())
        .collect();
    let untriaged = pr_untriaged_count(session);

    let mut list = div().flex().flex_col().gap(px(8.0));
    for finding in follow_ups {
        let id = finding
            .r#ref
            .as_ref()
            .map(|r| r.id.clone())
            .unwrap_or_default();
        let confirmed = finding
            .disposition
            .and_then(|d| v1::TriageDisposition::try_from(d).ok());
        let pending = session.snapshot.pending_triage(&id);
        let status_label = match (confirmed, pending) {
            (Some(d), _) => disposition_label(d).to_owned(),
            (None, Some(d)) => format!("{}…", disposition_label(d)),
            (None, None) => "untriaged".to_owned(),
        };
        let status_bg = if confirmed.is_some() {
            theme::STATUS_POSITIVE
        } else if pending.is_some() {
            theme::STATUS_BLUE
        } else {
            theme::STATUS_WARN
        };
        let status_fg = if confirmed.is_some() {
            AgentState::Running.color()
        } else if pending.is_some() {
            AgentState::Waiting.color()
        } else {
            AgentState::NeedsYou.color()
        };

        let actions = [
            ("Fix now", v1::TriageDisposition::FixNow, None),
            ("Bind lane", v1::TriageDisposition::BoundLane, None),
            (
                "Defer",
                v1::TriageDisposition::Deferred,
                Some("deferred in PR review"),
            ),
            ("Spawn hotfix", v1::TriageDisposition::HotfixSpawned, None),
        ];
        let mut buttons = div().flex().flex_row().items_center().gap(px(6.0));
        for (idx, (label, disp, reason)) in actions.into_iter().enumerate() {
            let finding_id = id.clone();
            let reason_owned = reason.map(str::to_owned);
            buttons = buttons.child(
                components::secondary_button(
                    SharedString::from(format!("pr-triage-{id}-{idx}")),
                    label,
                )
                .on_click(cx.listener(move |session, _, _, cx| {
                    session.triage_follow_up(&finding_id, disp, reason_owned.clone(), cx);
                })),
            );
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
                .border_color(if confirmed.is_none() {
                    AgentState::NeedsYou.color()
                } else {
                    theme::CARD_EDGE
                })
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
                                .child(follow_up_kind_label(finding.kind)),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(status_bg)
                                .font_family(theme::FONT_MONO)
                                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                                .text_color(status_fg)
                                .child(status_label),
                        ),
                )
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::INK,
                    finding.summary.clone(),
                ))
                .child(buttons),
        );
    }

    div()
        .flex()
        .flex_col()
        .size_full()
        .p(px(16.0))
        .gap(px(10.0))
        .child(components::section_label(format!(
            "FOLLOW-UPS TO TRIAGE ({untriaged})"
        )))
        .child(list)
        .into_any_element()
}

fn render_change_drawer(
    _session: &DesktopSession,
    pr: Option<&v1::PullRequest>,
    target: &PrInteractionTarget,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let head = pr.map_or(HEAD_248, |p| p.head_sha.as_str()).to_owned();

    let mut diff_rows = div().flex().flex_col().w_full();
    for line in &MAP_DIFF_LINES {
        let row_bg: Token = if line.selected {
            theme::STATUS_BLUE
        } else {
            match line.kind {
                DiffKind::Added => theme::STATUS_POSITIVE,
                DiffKind::Removed => theme::STATUS_RED,
                DiffKind::Context => theme::TRAY,
            }
        };
        let code_color = match line.kind {
            DiffKind::Added => theme::INK,
            DiffKind::Removed => AgentState::Failed.color(),
            DiffKind::Context => theme::BODY,
        };

        diff_rows =
            diff_rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .min_h(px(theme::size::MONO_LOG_LINE))
                    .bg(row_bg)
                    .child(div().w(px(3.0)).h(px(theme::size::MONO_LOG_LINE)).bg(
                        if line.selected {
                            AgentState::Waiting.color()
                        } else {
                            row_bg
                        },
                    ))
                    .child(
                        div()
                            .w(px(34.0))
                            .px(px(6.0))
                            .font_family(theme::FONT_MONO)
                            .text_size(theme::type_px(theme::size::MONO_LOG, bump))
                            .text_color(theme::TERTIARY)
                            .child(line.line_no),
                    )
                    .child(
                        div()
                            .w(px(14.0))
                            .font_family(theme::FONT_MONO)
                            .text_size(theme::type_px(theme::size::MONO_LOG, bump))
                            .text_color(code_color)
                            .child(line.prefix),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_family(theme::FONT_MONO)
                            .text_size(theme::type_px(theme::size::MONO_LOG, bump))
                            .text_color(code_color)
                            .child(line.code),
                    ),
            );
    }

    let quote_head = head.clone();
    div()
        .absolute()
        .left(px(16.0))
        .right(px(16.0))
        .bottom(px(12.0))
        .flex()
        .flex_col()
        .rounded(px(12.0))
        .bg(theme::TRAY)
        .border_1()
        .border_color(theme::LIP)
        .overflow_hidden()
        .child(div().w_full().h(px(1.0)).bg(theme::HIGHLIGHT))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(theme::LINE)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            components::mono(
                                theme::size::MONO_LOG + bump,
                                theme::INK,
                                "src/delivery/map.rs",
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::ACCENT,
                            "@@ -84,10 +84,16 @@ impl CourierMap",
                        )),
                )
                .child(
                    components::secondary_button("pr-drawer-close", "Close")
                        .h(px(24.0))
                        .px(px(8.0))
                        .on_click(cx.listener({
                            let close_target = target.clone();
                            move |session, _, _, cx| {
                                close_target.update(session, cx, |v| {
                                    v.pr_diff_open = false;
                                    if v.pr_sub_tab == PrSubTab::Changes {
                                        v.pr_sub_tab = PrSubTab::Overview;
                                    }
                                });
                            }
                        })),
                ),
        )
        .child(div().py(px(6.0)).child(diff_rows))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(12.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(theme::LINE)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    AgentState::Waiting.color(),
                    "src/delivery/map.rs:87-89 · 3 lines selected",
                ))
                .child(
                    components::primary_button("pr-quote-selection", "Quote selection").on_click(
                        cx.listener({
                            let quote_target = target.clone();
                            move |session, _, _, cx| {
                                let target_mission_id = quote_target.mission_id(session, cx);
                                let chip =
                                    format!("[quote src/delivery/map.rs:87-89 @ {quote_head}]");
                                session.append_quote_for_mission(&target_mission_id, &chip, cx);
                            }
                        }),
                    ),
                ),
        )
        .into_any_element()
}

fn render_action_strip(
    session: &DesktopSession,
    pr: Option<&v1::PullRequest>,
    selected_pr_id: &str,
    drawer_open: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let untriaged = pr_untriaged_count(session);
    let checks_failing = pr_checks_failing(session);
    let eligible = untriaged == 0 && !checks_failing;
    let head = pr.map_or(HEAD_248, |p| p.head_sha.as_str()).to_owned();
    let pr_id = pr
        .and_then(|p| p.r#ref.as_ref())
        .map_or_else(|| selected_pr_id.to_owned(), |r| r.id.clone());

    let approve_head = head.clone();
    let approve_btn = components::secondary_button("pr-approve", "Approve").on_click(cx.listener(
        move |session, _, _, cx| {
            let rpc = session
                .store
                .submit(Command::ApprovePr(v1::ApprovePrRequest {
                    meta: Some(v1::CommandMeta {
                        target: Some(v1::Target {
                            entity_id: Some(pr_id.clone()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    head_sha: approve_head.clone(),
                }));
            session.rt.spawn(rpc);
            cx.notify();
        },
    ));

    let merge_queue_btn = disabled_button("pr-merge-queue-disabled", "Merge queue", bump);

    let land_lane_btn = if eligible {
        components::secondary_button("pr-land-lane", "Land Lane")
            .on_click(cx.listener(move |session, _, _, cx| {
                session.land_lane(NODE_MAP_VIEW, &head, cx);
            }))
            .into_any_element()
    } else {
        disabled_button("pr-land-lane-disabled", "Land Lane", bump)
    };

    // Demote Send to Map view while the Change Drawer owns the single filled primary CTA.
    let send_btn = if drawer_open {
        components::secondary_button("pr-send-map-view", "Send to Map view")
            .on_click(cx.listener(|session, _, _, cx| {
                session.select_agent(Some(AGENT_MAP_VIEW.to_owned()), cx);
            }))
            .into_any_element()
    } else {
        components::primary_button("pr-send-map-view", "Send to Map view")
            .on_click(cx.listener(|session, _, _, cx| {
                session.select_agent(Some(AGENT_MAP_VIEW.to_owned()), cx);
            }))
            .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(6.0))
        .px(px(14.0))
        .py(px(10.0))
        .bg(theme::NAV)
        .border_t_1()
        .border_color(theme::HAIRLINE)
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
                        .child(approve_btn)
                        .child(merge_queue_btn)
                        .child(land_lane_btn),
                )
                .child(send_btn),
        )
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            theme::TERTIARY,
            "Merge queue and Land Lane require passing checks and triaged follow-ups.",
        ))
        .into_any_element()
}

fn disabled_button(id: &'static str, label: &'static str, bump: f32) -> AnyElement {
    div()
        .id(id)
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
        .child(label)
        .into_any_element()
}

fn selected_pr<'a>(
    session: &'a DesktopSession,
    selected_pr_id: &str,
) -> Option<&'a v1::PullRequest> {
    session
        .snapshot
        .prs
        .get(selected_pr_id)
        .or_else(|| session.snapshot.prs.get(PR_248))
        .or_else(|| session.snapshot.prs.values().next())
}

fn pr_title(pr_id: &str, pr: Option<&v1::PullRequest>) -> String {
    match pr_id {
        PR_248 => "#248 Live courier tracking".to_owned(),
        PR_193 => "#193 Map tiles".to_owned(),
        PR_251 => "#251 Offline banner".to_owned(),
        _ => match pr {
            Some(p) => format!("#{} {}", p.number, p.branch),
            None => "#248 Live courier tracking".to_owned(),
        },
    }
}

fn pr_untriaged_count(session: &DesktopSession) -> usize {
    session.snapshot.untriaged(NODE_MAP_VIEW).len()
}

fn pr_checks_failing(session: &DesktopSession) -> bool {
    if let Some(gate) = session.snapshot.lane_gates.get(NODE_MAP_VIEW) {
        return !gate.eligible && pr_untriaged_count(session) == 0;
    }
    session.snapshot.prs.contains_key(PR_248)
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
